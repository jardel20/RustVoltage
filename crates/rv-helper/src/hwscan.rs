//! Testes do Hardware Scan que rodam no helper (root): memória e disco.
//!
//! Os testes de bateria, temperatura, Wi-Fi, CPU e firmware rodam no rv-core, como usuário
//! comum. Esta função é bloqueante: o engine a chama dentro de `spawn_blocking`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rv_dbus::{DiagStatus, DiagnosticDetail, DiagnosticKind, DiagnosticResult, SsdDevice};

use crate::engine::Config;
use crate::{memtest, smart, sysfs};

const MIB: u64 = 1024 * 1024;
/// Abaixo disso o teste de memória não faz sentido.
const MEMORIA_MINIMA_MIB: u64 = 16;
/// Temperatura de alerta do SSD (°C).
const SSD_TEMP_ALERTA: f32 = 70.0;

fn agora() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Executa um teste do helper. `progresso(percent, mensagem)` recebe o andamento.
pub fn run(
    kind: DiagnosticKind,
    cfg: &Config,
    cancelar: &AtomicBool,
    progresso: &mut dyn FnMut(u8, &str),
) -> DiagnosticResult {
    let inicio = agora();
    match kind {
        DiagnosticKind::Memory => memoria(cfg, cancelar, progresso, inicio),
        DiagnosticKind::Disk => disco(cfg, cancelar, progresso, inicio),
        outro => DiagnosticResult::new(
            outro,
            inicio,
            agora(),
            "Este teste roda no aplicativo, não no helper.",
            vec![DiagnosticDetail::new(
                "Onde roda",
                "rv-core (usuário comum)",
                DiagStatus::Skipped,
            )],
        ),
    }
}

fn memoria(
    cfg: &Config,
    cancelar: &AtomicBool,
    progresso: &mut dyn FnMut(u8, &str),
    inicio: u64,
) -> DiagnosticResult {
    let teto = cfg.memory_limit_mib;
    // Metade da memória disponível, no máximo o teto configurado.
    let alvo = match sysfs::mem_available_kib(&cfg.sysfs_root) {
        Some(kib) => teto.min((kib / 1024) / 2),
        None => teto,
    };
    if alvo < MEMORIA_MINIMA_MIB {
        return DiagnosticResult::new(
            DiagnosticKind::Memory,
            inicio,
            agora(),
            format!("Memória livre insuficiente (mínimo {MEMORIA_MINIMA_MIB} MiB para o teste)."),
            vec![DiagnosticDetail::new(
                "Memória testada",
                format!("{alvo} MiB"),
                DiagStatus::Skipped,
            )],
        );
    }
    let semente = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.subsec_nanos() as u64 ^ d.as_secs());
    let Some(rel) = memtest::run(alvo, semente, progresso, cancelar) else {
        return DiagnosticResult::cancelled(DiagnosticKind::Memory, inicio, agora());
    };

    let mut detalhes = vec![DiagnosticDetail::new(
        "Memória testada",
        format!("{} MiB", rel.mib),
        DiagStatus::Pass,
    )];
    for p in &rel.padroes {
        detalhes.push(DiagnosticDetail::new(
            format!("Padrão: {}", p.padrao.nome()),
            format!("{} erros", p.erros),
            if p.erros == 0 {
                DiagStatus::Pass
            } else {
                DiagStatus::Fail
            },
        ));
    }
    detalhes.push(DiagnosticDetail::new(
        "Travada na RAM (mlock)",
        if rel.travada {
            "sim"
        } else {
            "não (limite de memória travada)"
        },
        if rel.travada {
            DiagStatus::Pass
        } else {
            DiagStatus::Warning
        },
    ));
    detalhes.push(DiagnosticDetail::new(
        "Tempo",
        format!("{:.1} s", rel.segundos),
        DiagStatus::Pass,
    ));
    let erros = rel.erros_totais();
    let resumo = if erros == 0 {
        format!(
            "Nenhum erro em {} MiB. O teste roda dentro do sistema e não substitui o memtest86+ fora do sistema operacional.",
            rel.mib
        )
    } else {
        format!(
            "{erros} erros de memória detectados. Rode o memtest86+ fora do sistema operacional para confirmar."
        )
    };
    DiagnosticResult::new(DiagnosticKind::Memory, inicio, agora(), resumo, detalhes)
}

fn disco(
    cfg: &Config,
    cancelar: &AtomicBool,
    progresso: &mut dyn FnMut(u8, &str),
    inicio: u64,
) -> DiagnosticResult {
    let discos = sysfs::disks(&cfg.sysfs_root);
    let Some(disco) = discos.first() else {
        return DiagnosticResult::new(
            DiagnosticKind::Disk,
            inicio,
            agora(),
            "Nenhum disco encontrado.",
            vec![DiagnosticDetail::new("Discos", "0", DiagStatus::Skipped)],
        );
    };
    let mut detalhes = Vec::new();

    progresso(5, "Consultando SMART");
    let saude = smart::health_of(&cfg.tools.smartctl, disco);
    detalhes_smart(&saude, &mut detalhes);
    if cancelar.load(Ordering::Relaxed) {
        return DiagnosticResult::cancelled(DiagnosticKind::Disk, inicio, agora());
    }

    if saude.error.is_none() && cfg.self_test_max_secs > 0 {
        autoteste(cfg, &saude, cancelar, progresso, &mut detalhes);
        if cancelar.load(Ordering::Relaxed) {
            return DiagnosticResult::cancelled(DiagnosticKind::Disk, inicio, agora());
        }
    }

    if cfg.raw_read && cfg.disk_read_mib > 0 {
        progresso(70, "Leitura bruta");
        let semente = agora() | 1;
        let resultado = smart::raw_read(
            &disco.block_path,
            disco.size_bytes,
            cfg.disk_read_mib * MIB,
            semente,
            &mut |lidos, total| {
                let pct = 70 + (lidos * 25 / total.max(1)) as u8;
                progresso(pct, "Leitura bruta");
            },
            cancelar,
        );
        match resultado {
            Err(e) => detalhes.push(DiagnosticDetail::new(
                "Leitura bruta",
                format!("não foi possível ler {}: {e}", disco.block_path.display()),
                DiagStatus::Warning,
            )),
            Ok(r) => {
                let mut valor = format!("{:.0} MiB/s, {} erros", r.mib_per_s, r.errors);
                if !r.direct {
                    valor.push_str(" (sem O_DIRECT: leitura pelo cache)");
                }
                let status = if r.errors > 0 {
                    DiagStatus::Fail
                } else {
                    DiagStatus::Pass
                };
                detalhes.push(DiagnosticDetail::new(
                    format!("Leitura bruta de {} MiB (somente leitura)", r.bytes / MIB),
                    valor,
                    status,
                ));
            }
        }
        if cancelar.load(Ordering::Relaxed) {
            return DiagnosticResult::cancelled(DiagnosticKind::Disk, inicio, agora());
        }
    }

    progresso(100, "Concluído");
    let status = DiagStatus::worst_of(detalhes.iter().map(|d| d.status));
    let resumo = match status {
        DiagStatus::Fail => {
            "Problemas detectados no disco. Faça backup antes de qualquer outra ação."
        }
        DiagStatus::Warning => "Disco funcional, com avisos a conferir.",
        _ => "Disco saudável nos testes realizados.",
    };
    DiagnosticResult::new(DiagnosticKind::Disk, inicio, agora(), resumo, detalhes)
}

fn detalhes_smart(s: &SsdDevice, out: &mut Vec<DiagnosticDetail>) {
    if let Some(erro) = &s.error {
        out.push(DiagnosticDetail::new(
            "SMART",
            erro.clone(),
            DiagStatus::Skipped,
        ));
        return;
    }
    let modelo = if s.model.is_empty() {
        s.device.clone()
    } else {
        format!("{} ({})", s.model, s.device)
    };
    out.push(DiagnosticDetail::new(
        "Dispositivo",
        modelo,
        DiagStatus::Pass,
    ));
    if let Some(ok) = s.smart_passed {
        out.push(DiagnosticDetail::new(
            "Autoavaliação SMART",
            if ok { "aprovado" } else { "reprovado" },
            if ok {
                DiagStatus::Pass
            } else {
                DiagStatus::Fail
            },
        ));
    }
    if let Some(p) = s.percentage_used {
        let status = if p >= 80 {
            DiagStatus::Warning
        } else {
            DiagStatus::Pass
        };
        out.push(DiagnosticDetail::new("Desgaste", format!("{p} %"), status));
    }
    if let (Some(spare), Some(limite)) = (s.available_spare, s.available_spare_threshold) {
        let status = if spare < limite {
            DiagStatus::Fail
        } else if spare <= limite + 10 {
            DiagStatus::Warning
        } else {
            DiagStatus::Pass
        };
        out.push(DiagnosticDetail::new(
            "Reserva disponível",
            format!("{spare} % (limite {limite} %)"),
            status,
        ));
    }
    if let Some(erros) = s.media_errors {
        out.push(DiagnosticDetail::new(
            "Erros de mídia",
            erros.to_string(),
            if erros > 0 {
                DiagStatus::Fail
            } else {
                DiagStatus::Pass
            },
        ));
    }
    if let Some(aviso) = s.critical_warning {
        out.push(DiagnosticDetail::new(
            "Aviso crítico (NVMe)",
            format!("{aviso:#04x}"),
            if aviso != 0 {
                DiagStatus::Fail
            } else {
                DiagStatus::Pass
            },
        ));
    }
    if let Some(t) = s.temperature_c {
        out.push(DiagnosticDetail::new(
            "Temperatura",
            format!("{t:.0} °C"),
            if t >= SSD_TEMP_ALERTA {
                DiagStatus::Warning
            } else {
                DiagStatus::Pass
            },
        ));
    }
    if let Some(h) = s.power_on_hours {
        out.push(DiagnosticDetail::new(
            "Horas ligado",
            h.to_string(),
            DiagStatus::Pass,
        ));
    }
}

fn autoteste(
    cfg: &Config,
    saude: &SsdDevice,
    cancelar: &AtomicBool,
    progresso: &mut dyn FnMut(u8, &str),
    detalhes: &mut Vec<DiagnosticDetail>,
) {
    let dispositivo = saude.device.as_str();
    progresso(15, "Autoteste curto");
    if let Err(e) = smart::start_short_test(&cfg.tools.smartctl, dispositivo) {
        detalhes.push(DiagnosticDetail::new(
            "Autoteste curto",
            e,
            DiagStatus::Skipped,
        ));
        return;
    }
    let inicio = Instant::now();
    let limite = Duration::from_secs(cfg.self_test_max_secs);
    let espera = Duration::from_millis(cfg.self_test_poll_ms);
    let mut resultado: Option<bool> = None;
    let mut terminou = false;
    while inicio.elapsed() < limite && !cancelar.load(Ordering::Relaxed) {
        // Dorme em fatias curtas para responder rápido ao cancelamento.
        let fim = Instant::now() + espera;
        while Instant::now() < fim && !cancelar.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100).min(espera));
        }
        let frac = (inicio.elapsed().as_secs_f64() / limite.as_secs_f64().max(1.0)).min(1.0);
        progresso(15 + (frac * 50.0) as u8, "Autoteste curto em andamento");
        match smart::run_json(&cfg.tools.smartctl, &["-a", dispositivo]) {
            Ok(j) => {
                if !smart::test_running(&j) {
                    resultado = smart::test_result(&j);
                    terminou = true;
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if cancelar.load(Ordering::Relaxed) {
        return;
    }
    let detalhe = match (terminou, resultado) {
        (true, Some(true)) => {
            DiagnosticDetail::new("Autoteste curto", "concluído sem erro", DiagStatus::Pass)
        }
        (true, Some(false)) => DiagnosticDetail::new("Autoteste curto", "falhou", DiagStatus::Fail),
        (true, None) => DiagnosticDetail::new(
            "Autoteste curto",
            "concluído, mas o log não trouxe o resultado",
            DiagStatus::Skipped,
        ),
        (false, _) => DiagnosticDetail::new(
            "Autoteste curto",
            "tempo esgotado antes do fim",
            DiagStatus::Warning,
        ),
    };
    detalhes.push(detalhe);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn cfg_de_teste(raiz: &Path, smartctl: PathBuf) -> Config {
        let mut cfg = Config::new(raiz, raiz.join("estado"));
        cfg.tools.smartctl = smartctl;
        cfg.memory_limit_mib = 2;
        cfg.raw_read = false;
        cfg.self_test_max_secs = 0;
        cfg
    }

    #[test]
    fn memoria_pequena_passa() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg_de_teste(dir.path(), PathBuf::from("/nao-existe"));
        let cancelar = AtomicBool::new(false);
        let r = run(DiagnosticKind::Memory, &cfg, &cancelar, &mut |_, _| {});
        assert_eq!(r.kind, DiagnosticKind::Memory);
        assert_eq!(
            r.status,
            DiagStatus::Skipped,
            "teto de 2 MiB fica abaixo do mínimo"
        );
    }

    #[test]
    fn disco_sem_sysfs_e_pulado() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg_de_teste(dir.path(), PathBuf::from("/nao-existe"));
        let cancelar = AtomicBool::new(false);
        let r = run(DiagnosticKind::Disk, &cfg, &cancelar, &mut |_, _| {});
        assert_eq!(r.status, DiagStatus::Skipped);
        assert!(r.summary.contains("Nenhum disco"));
    }

    #[test]
    fn tipo_do_app_e_recusado_com_pulado() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg_de_teste(dir.path(), PathBuf::from("/nao-existe"));
        let cancelar = AtomicBool::new(false);
        let r = run(DiagnosticKind::Battery, &cfg, &cancelar, &mut |_, _| {});
        assert_eq!(r.status, DiagStatus::Skipped);
    }
}
