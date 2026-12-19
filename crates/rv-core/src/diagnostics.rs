//! Hardware Scan: diagnósticos do notebook, com a mesma API para o app e a CLI.
//!
//! Onde cada teste roda:
//! - Como usuário comum, aqui: `battery`, `thermal`, `wireless`, `firmware` (fwupd) e `cpu`
//!   (estresse de 30 a 60 s em todos os núcleos).
//! - No helper (root), por `StartDiagnostic`: `memory` (teste de RAM com mlock quando
//!   possível) e `disk` (SMART, autoteste curto e leitura bruta somente leitura).
//! - `full` roda todos em sequência.
//!
//! Os resultados locais ficam em `diagnostics.json` no diretório de dados do usuário.
//! Os do helper ficam no estado dele (`LastDiagnostics`). [`ultimos`] junta os dois.
//!
//! Este módulo nunca escreve em sysfs. O teste de memória do helper não substitui o
//! memtest86+ fora do sistema operacional, e isso aparece no resumo.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use rv_dbus::{DiagStatus, DiagnosticDetail, DiagnosticKind, DiagnosticResult};

use crate::sysfs::SysfsRoot;
use crate::{Error, Result, battery, helper, thermal};

/// Duração padrão do estresse de CPU, em segundos (a faixa aceita é 30 a 60).
pub const CPU_SECS_PADRAO: u64 = 45;
/// Temperatura (°C) a partir da qual o estresse de CPU vira aviso.
const CPU_TEMP_AVISO: f32 = 95.0;
/// Temperatura (°C) a partir da qual o estresse de CPU vira falha.
const CPU_TEMP_FALHA: f32 = 100.0;
/// Bateria: saúde abaixo disto vira aviso, e abaixo de `SAUDE_FALHA` vira falha.
const SAUDE_AVISO: f32 = 80.0;
const SAUDE_FALHA: f32 = 60.0;
/// Ciclos a partir dos quais a bateria é sinalizada (igual ao padrão das notificações).
const CICLOS_AVISO: u32 = 800;

fn agora() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Executa um diagnóstico. `progresso(percent, mensagem)` recebe o andamento e
/// `cancelar` interrompe o teste em execução. Para `Full`, o progresso cobre todos os
/// testes em sequência. Resultados locais são gravados em `diagnostics.json`.
pub async fn run<F>(
    kind: DiagnosticKind,
    mut progresso: F,
    cancelar: Arc<AtomicBool>,
) -> Result<DiagnosticResult>
where
    F: FnMut(u8, &str) + Send,
{
    if kind != DiagnosticKind::Full {
        return run_um(kind, &mut progresso, cancelar).await;
    }
    let inicio = agora();
    let todos = DiagnosticKind::SINGLE;
    let n = todos.len() as u8;
    let mut detalhes = Vec::new();
    for (i, sub) in todos.iter().enumerate() {
        if cancelar.load(Ordering::Relaxed) {
            break;
        }
        let base = (i as u8) * (100 / n);
        let fatia = 100 / n;
        let mut repassa = |p: u8, m: &str| {
            progresso(base.saturating_add(p.saturating_mul(fatia) / 100), m);
        };
        // Falha de um teste (ex.: helper ausente) vira "ignorado" e o Completo segue.
        match run_um(*sub, &mut repassa, Arc::clone(&cancelar)).await {
            Ok(r) => detalhes.push(DiagnosticDetail::new(sub.as_str(), r.summary, r.status)),
            Err(e) => detalhes.push(DiagnosticDetail::new(
                sub.as_str(),
                e.to_string(),
                DiagStatus::Skipped,
            )),
        }
    }
    let resultado = if cancelar.load(Ordering::Relaxed) {
        DiagnosticResult::cancelled(DiagnosticKind::Full, inicio, agora())
    } else {
        DiagnosticResult::new(
            DiagnosticKind::Full,
            inicio,
            agora(),
            "Diagnóstico completo concluído.",
            detalhes,
        )
    };
    persiste(&resultado);
    Ok(resultado)
}

/// Um tipo só: local (em thread bloqueante) ou no helper.
async fn run_um(
    kind: DiagnosticKind,
    progresso: &mut (dyn FnMut(u8, &str) + Send),
    cancelar: Arc<AtomicBool>,
) -> Result<DiagnosticResult> {
    let resultado = if kind.runs_in_helper() {
        return run_no_helper(kind, progresso, &cancelar).await;
    } else {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u8, String)>();
        let cancelar_local = Arc::clone(&cancelar);
        let mut tarefa = tokio::task::spawn_blocking(move || {
            let mut p = move |pct: u8, m: &str| {
                let _ = tx.send((pct, m.to_owned()));
            };
            executa_local(kind, &cancelar_local, &mut p)
        });
        let mut aberto = true;
        let resultado = loop {
            tokio::select! {
                msg = rx.recv(), if aberto => match msg {
                    Some((p, m)) => progresso(p, &m),
                    None => aberto = false,
                },
                res = &mut tarefa => break res,
            }
        };
        while let Ok((p, m)) = rx.try_recv() {
            progresso(p, &m);
        }
        resultado.map_err(|e| Error::Config(format!("teste {kind} interrompido: {e}")))?
    };
    persiste(&resultado);
    Ok(resultado)
}

/// Grava o resultado em `diagnostics.json`. Falha de disco só gera aviso no log.
fn persiste(resultado: &DiagnosticResult) {
    if let Some(Err(e)) = ficheiro_padrao().map(|c| salva_em(&c, resultado)) {
        tracing::warn!(erro = %e, "resultado do diagnóstico não foi salvo");
    }
}

fn executa_local(
    kind: DiagnosticKind,
    cancelar: &AtomicBool,
    progresso: &mut dyn FnMut(u8, &str),
) -> DiagnosticResult {
    let raiz = SysfsRoot::default();
    let inicio = agora();
    match kind {
        DiagnosticKind::Battery => bateria_check(&raiz, inicio),
        DiagnosticKind::Thermal => termicos_check(&raiz, inicio),
        DiagnosticKind::Wireless => sem_fio_check(&raiz, inicio),
        DiagnosticKind::Cpu => cpu_stress(&raiz, CPU_SECS_PADRAO, cancelar, progresso, inicio),
        // Firmware precisa de D-Bus assíncrono: tratado em `firmware_check`.
        DiagnosticKind::Firmware => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            match rt {
                Ok(rt) => rt.block_on(firmware_check(inicio)),
                Err(e) => DiagnosticResult::new(
                    kind,
                    inicio,
                    agora(),
                    "Não foi possível consultar o fwupd.",
                    vec![DiagnosticDetail::new(
                        "fwupd",
                        e.to_string(),
                        DiagStatus::Skipped,
                    )],
                ),
            }
        }
        outro => DiagnosticResult::new(
            outro,
            inicio,
            agora(),
            "Este tipo não roda localmente.",
            Vec::new(),
        ),
    }
}

async fn run_no_helper(
    kind: DiagnosticKind,
    progresso: &mut (dyn FnMut(u8, &str) + Send),
    cancelar: &Arc<AtomicBool>,
) -> Result<DiagnosticResult> {
    let proxy = helper::connect().await?;
    // Assina antes de iniciar: sinais que chegam antes do id não se perdem.
    let mut progressos = proxy.receive_diagnostic_progress().await?;
    let mut fins = proxy.receive_diagnostic_finished().await?;
    // Se o helper cair no meio do teste, os sinais param sem aviso. Esta assinatura
    // detecta a queda do dono do nome, para a chamada não ficar presa.
    let mut dono = proxy.inner().receive_owner_changed().await?;
    let id = proxy
        .start_diagnostic(kind.as_str())
        .await
        .map_err(|e| Error::Config(helper::friendly_error(&e)))?;
    let mut cancelamento_enviado = false;
    // Intervalo criado fora do loop: o cancelamento é checado a cada tique, mesmo com
    // sinais de progresso chegando o tempo todo.
    let mut tique = tokio::time::interval(Duration::from_millis(200));
    loop {
        tokio::select! {
            Some(sinal) = progressos.next() => {
                if let Some(a) = sinal.args().ok().filter(|a| *a.id() == id) {
                    progresso(*a.percent(), a.message());
                }
            }
            Some(sinal) = fins.next() => {
                if let Some(a) = sinal.args().ok().filter(|a| *a.id() == id) {
                    return serde_json::from_str::<DiagnosticResult>(a.result_json())
                        .map_err(|e| Error::Config(format!("resultado do helper inválido: {e}")));
                }
            }
            Some(novo_dono) = dono.next() => {
                if novo_dono.is_none() {
                    return Err(Error::Config(
                        "o helper parou durante o diagnóstico".to_owned(),
                    ));
                }
            }
            _ = tique.tick() => {
                if !cancelamento_enviado && cancelar.load(Ordering::Relaxed) {
                    cancelamento_enviado = true;
                    let _ = proxy.cancel_diagnostic(&id).await;
                }
            }
        }
    }
}

/// Último resultado de cada tipo, juntando os resultados locais e os do helper (o mais
/// recente vence). Falhas do helper são ignoradas: ele pode estar inativo.
pub async fn ultimos() -> BTreeMap<String, DiagnosticResult> {
    let mut mapa = ficheiro_padrao().map(|p| le_de(&p)).unwrap_or_default();
    let do_helper = match helper::connect().await {
        Ok(proxy) => proxy.last_diagnostics().await.ok(),
        Err(_) => None,
    };
    let do_helper = do_helper
        .and_then(|json| serde_json::from_str::<BTreeMap<String, DiagnosticResult>>(&json).ok())
        .unwrap_or_default();
    for (k, r) in do_helper {
        let mais_novo = mapa
            .get(&k)
            .is_none_or(|atual| r.finished >= atual.finished);
        if mais_novo {
            mapa.insert(k, r);
        }
    }
    mapa
}

/// Caminho padrão de `diagnostics.json` (diretório de dados do usuário).
pub fn ficheiro_padrao() -> Option<PathBuf> {
    directories::ProjectDirs::from("org", "rustvoltage", "rustvoltage")
        .map(|d| d.data_dir().join("diagnostics.json"))
}

/// Lê o mapa `{tipo: resultado}` de um arquivo. Ausente ou corrompido vira vazio.
pub fn le_de(path: &Path) -> BTreeMap<String, DiagnosticResult> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Grava o resultado no mapa do arquivo (substitui o do mesmo tipo), de forma atômica.
pub fn salva_em(path: &Path, resultado: &DiagnosticResult) -> Result<()> {
    let mut mapa = le_de(path);
    mapa.insert(resultado.kind.as_str().to_owned(), resultado.clone());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|source| Error::Io {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    let json = serde_json::to_vec_pretty(&mapa)
        .map_err(|e| Error::Config(format!("JSON do diagnóstico: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|source| Error::Io {
        path: tmp.clone(),
        source,
    })?;
    std::fs::rename(&tmp, path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn resumo(nome: &str, status: DiagStatus) -> String {
    match status {
        DiagStatus::Pass => format!("{nome}: sem problemas."),
        DiagStatus::Warning => format!("{nome}: há avisos a conferir."),
        DiagStatus::Fail => format!("{nome}: problemas encontrados."),
        DiagStatus::Skipped => format!("{nome}: não foi possível verificar."),
        DiagStatus::Cancelled => format!("{nome}: cancelado."),
    }
}

fn bateria_check(root: &SysfsRoot, inicio: u64) -> DiagnosticResult {
    let kind = DiagnosticKind::Battery;
    let info = match battery::read(root) {
        Ok(Some(info)) => info,
        _ => {
            return DiagnosticResult::new(
                kind,
                inicio,
                agora(),
                "Nenhuma bateria encontrada.",
                vec![DiagnosticDetail::new(
                    "Bateria",
                    "ausente",
                    DiagStatus::Skipped,
                )],
            );
        }
    };
    let mut d = Vec::new();
    if info.health_percent > 0.0 {
        let st = if info.health_percent < SAUDE_FALHA {
            DiagStatus::Fail
        } else if info.health_percent < SAUDE_AVISO {
            DiagStatus::Warning
        } else {
            DiagStatus::Pass
        };
        d.push(DiagnosticDetail::new(
            "Saúde",
            format!("{:.0} %", info.health_percent),
            st,
        ));
    } else {
        d.push(DiagnosticDetail::new(
            "Saúde",
            "não calculável",
            DiagStatus::Skipped,
        ));
    }
    if let Some(c) = info.cycle_count {
        let st = if c >= CICLOS_AVISO {
            DiagStatus::Warning
        } else {
            DiagStatus::Pass
        };
        d.push(DiagnosticDetail::new("Ciclos", c.to_string(), st));
    }
    if info.voltage_min_design_v > 0.0 && info.voltage_v > 0.0 {
        let st = if info.voltage_v < info.voltage_min_design_v {
            DiagStatus::Warning
        } else {
            DiagStatus::Pass
        };
        d.push(DiagnosticDetail::new(
            "Tensão",
            format!(
                "{:.2} V (mínimo de projeto {:.2} V)",
                info.voltage_v, info.voltage_min_design_v
            ),
            st,
        ));
    }
    // Estado coerente com o carregador: na tomada não deveria descarregar.
    let incoerente = (info.ac_online && info.status == battery::ChargeStatus::Discharging)
        || (!info.ac_online && info.status == battery::ChargeStatus::Charging);
    d.push(DiagnosticDetail::new(
        "Estado de carga",
        format!(
            "{:?}, carregador {}",
            info.status,
            if info.ac_online {
                "ligado"
            } else {
                "desligado"
            }
        ),
        if incoerente {
            DiagStatus::Warning
        } else {
            DiagStatus::Pass
        },
    ));
    if let Some(modo) = &info.charge_type {
        d.push(DiagnosticDetail::new(
            "Modo de carga",
            modo.clone(),
            DiagStatus::Pass,
        ));
    }
    let status = DiagStatus::worst_of(d.iter().map(|x| x.status));
    DiagnosticResult::new(kind, inicio, agora(), resumo("Bateria", status), d)
}

fn termicos_check(root: &SysfsRoot, inicio: u64) -> DiagnosticResult {
    let sensores = thermal::read(root);
    if sensores.is_empty() {
        return DiagnosticResult::new(
            DiagnosticKind::Thermal,
            inicio,
            agora(),
            "Nenhum sensor de temperatura encontrado.",
            vec![DiagnosticDetail::new("Sensores", "0", DiagStatus::Skipped)],
        );
    }
    let mut d = Vec::new();
    // Núcleos individuais viram uma linha só (o máximo), para a lista não ficar enorme.
    let nucleos: Vec<&thermal::Sensor> = sensores
        .iter()
        .filter(|s| s.label.starts_with("Núcleo "))
        .collect();
    for s in sensores.iter().filter(|s| !s.label.starts_with("Núcleo ")) {
        d.push(detalhe_sensor(s));
    }
    if let Some(quente) = nucleos
        .iter()
        .copied()
        .max_by(|a, b| a.celsius.total_cmp(&b.celsius))
    {
        let mut det = detalhe_sensor(quente);
        det.label = format!("Núcleos ({} sensores), o mais quente", nucleos.len());
        d.push(det);
    }
    let status = DiagStatus::worst_of(d.iter().map(|x| x.status));
    DiagnosticResult::new(
        DiagnosticKind::Thermal,
        inicio,
        agora(),
        resumo("Temperaturas", status),
        d,
    )
}

/// Linha de diagnóstico para um sensor de temperatura. Leitura fora de faixa física é
/// erro do sensor, não do notebook.
fn detalhe_sensor(s: &thermal::Sensor) -> DiagnosticDetail {
    let st = if !(-20.0..=125.0).contains(&s.celsius) || s.critical.is_some_and(|c| s.celsius >= c)
    {
        DiagStatus::Fail
    } else if s.celsius >= 90.0 {
        DiagStatus::Warning
    } else {
        DiagStatus::Pass
    };
    DiagnosticDetail::new(s.label.clone(), format!("{:.0} °C", s.celsius), st)
}

fn sem_fio_check(root: &SysfsRoot, inicio: u64) -> DiagnosticResult {
    let mut d = Vec::new();
    let redes: Vec<String> = root
        .list_dir("/sys/class/net")
        .into_iter()
        .filter(|n| root.exists(format!("/sys/class/net/{n}/wireless")))
        .collect();
    d.push(if redes.is_empty() {
        DiagnosticDetail::new("Wi-Fi", "nenhuma interface encontrada", DiagStatus::Warning)
    } else {
        DiagnosticDetail::new("Wi-Fi", redes.join(", "), DiagStatus::Pass)
    });
    let bt: Vec<String> = root
        .list_dir("/sys/class/bluetooth")
        .into_iter()
        .filter(|n| n.starts_with("hci"))
        .collect();
    d.push(if bt.is_empty() {
        DiagnosticDetail::new("Bluetooth", "sem adaptador", DiagStatus::Skipped)
    } else {
        DiagnosticDetail::new("Bluetooth", bt.join(", "), DiagStatus::Pass)
    });
    // rfkill: bloqueio por software ou hardware derruba o rádio.
    for chave in root.list_dir("/sys/class/rfkill") {
        let base = format!("/sys/class/rfkill/{chave}");
        let tipo = root.read_string(format!("{base}/type")).unwrap_or_default();
        if tipo != "wlan" && tipo != "bluetooth" {
            continue;
        }
        let soft = root.read_string(format!("{base}/soft")).as_deref() == Some("1");
        let hard = root.read_string(format!("{base}/hard")).as_deref() == Some("1");
        let st = if soft || hard {
            DiagStatus::Warning
        } else {
            DiagStatus::Pass
        };
        let texto = match (soft, hard) {
            (true, true) => "bloqueado por software e hardware",
            (true, false) => "bloqueado por software",
            (false, true) => "bloqueado por hardware",
            _ => "liberado",
        };
        d.push(DiagnosticDetail::new(
            format!("rfkill {tipo} ({chave})"),
            texto,
            st,
        ));
    }
    let status = DiagStatus::worst_of(d.iter().map(|x| x.status));
    DiagnosticResult::new(
        DiagnosticKind::Wireless,
        inicio,
        agora(),
        resumo("Sem fio", status),
        d,
    )
}

/// Atualizações de firmware via fwupd (D-Bus do sistema, leitura sem root).
async fn firmware_check(inicio: u64) -> DiagnosticResult {
    let kind = DiagnosticKind::Firmware;
    let conexao = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(e) => {
            return DiagnosticResult::new(
                kind,
                inicio,
                agora(),
                "Barramento do sistema indisponível.",
                vec![DiagnosticDetail::new(
                    "fwupd",
                    e.to_string(),
                    DiagStatus::Skipped,
                )],
            );
        }
    };
    let proxy = match zbus::Proxy::new(
        &conexao,
        "org.freedesktop.fwupd",
        "/",
        "org.freedesktop.fwupd",
    )
    .await
    {
        Ok(p) => p,
        Err(e) => {
            return DiagnosticResult::new(
                kind,
                inicio,
                agora(),
                "fwupd indisponível.",
                vec![DiagnosticDetail::new(
                    "fwupd",
                    e.to_string(),
                    DiagStatus::Skipped,
                )],
            );
        }
    };
    type Dispositivo = std::collections::HashMap<String, zbus::OwnedVariant>;
    let dispositivos: Vec<Dispositivo> = match proxy.call("GetDevices", &()).await {
        Ok(d) => d,
        Err(e) => {
            return DiagnosticResult::new(
                kind,
                inicio,
                agora(),
                "fwupd não respondeu.",
                vec![DiagnosticDetail::new(
                    "GetDevices",
                    e.to_string(),
                    DiagStatus::Skipped,
                )],
            );
        }
    };
    let mut d = vec![DiagnosticDetail::new(
        "Dispositivos com firmware",
        dispositivos.len().to_string(),
        DiagStatus::Pass,
    )];
    let mut pendentes = Vec::new();
    for dev in &dispositivos {
        let Some(id) = dev
            .get("DeviceId")
            .and_then(|v| <String>::try_from(v.clone()).ok())
        else {
            continue;
        };
        let nome = dev
            .get("Name")
            .and_then(|v| <String>::try_from(v.clone()).ok())
            .unwrap_or_else(|| id.clone());
        // GetUpgrades falha quando não há atualização ("nothing to do"): isso é "nenhuma".
        let atualizacoes: std::result::Result<Vec<Dispositivo>, zbus::Error> =
            proxy.call("GetUpgrades", &(id.as_str(),)).await;
        if atualizacoes.is_ok_and(|v| !v.is_empty()) {
            pendentes.push(nome);
        }
    }
    d.push(if pendentes.is_empty() {
        DiagnosticDetail::new("Atualizações pendentes", "nenhuma", DiagStatus::Pass)
    } else {
        DiagnosticDetail::new(
            "Atualizações pendentes",
            pendentes.join(", "),
            DiagStatus::Warning,
        )
    });
    let status = DiagStatus::worst_of(d.iter().map(|x| x.status));
    DiagnosticResult::new(kind, inicio, agora(), resumo("Firmware", status), d)
}

/// Soma dos contadores de limitação térmica de todos os núcleos.
fn limitacao_total(root: &SysfsRoot) -> Option<u64> {
    let cpus = cpus(root);
    let mut soma = None;
    for c in cpus {
        if let Some(v) = root.read_u64(format!(
            "/sys/devices/system/cpu/{c}/thermal_throttle/core_throttle_count"
        )) {
            soma = Some(soma.unwrap_or(0) + v);
        }
    }
    soma
}

/// Frequência média atual (kHz) entre os núcleos.
fn freq_media_khz(root: &SysfsRoot) -> Option<f64> {
    let valores: Vec<u64> = cpus(root)
        .into_iter()
        .filter_map(|c| {
            root.read_u64(format!(
                "/sys/devices/system/cpu/{c}/cpufreq/scaling_cur_freq"
            ))
        })
        .collect();
    if valores.is_empty() {
        None
    } else {
        Some(valores.iter().sum::<u64>() as f64 / valores.len() as f64)
    }
}

fn cpus(root: &SysfsRoot) -> Vec<String> {
    root.list_dir("/sys/devices/system/cpu")
        .into_iter()
        .filter(|n| {
            n.strip_prefix("cpu")
                .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect()
}

/// Estresse de CPU: todos os núcleos ocupados por `secs` segundos, amostrando
/// temperatura, frequência e limitação térmica.
fn cpu_stress(
    root: &SysfsRoot,
    secs: u64,
    cancelar: &AtomicBool,
    progresso: &mut dyn FnMut(u8, &str),
    inicio: u64,
) -> DiagnosticResult {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let limitacao_antes = limitacao_total(root);
    let parar = Arc::new(AtomicBool::new(false));
    let trabalhadores: Vec<_> = (0..threads)
        .map(|_| {
            let parar = Arc::clone(&parar);
            std::thread::spawn(move || {
                let mut x: u64 = 1;
                while !parar.load(Ordering::Relaxed) {
                    for _ in 0..1_000_000 {
                        x = std::hint::black_box(
                            x.wrapping_mul(6_364_136_223_846_793_005)
                                .wrapping_add(1_442_695_040_888_963_407),
                        );
                    }
                }
                std::hint::black_box(x)
            })
        })
        .collect();

    let total = secs.max(1);
    let mut frequencias = Vec::new();
    let mut temp_max: Option<f32> = None;
    for s in 0..total {
        if cancelar.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
        progresso(((s + 1) * 100 / total) as u8, "Estresse da CPU");
        if let Some(f) = freq_media_khz(root) {
            frequencias.push(f);
        }
        if let Some(t) = thermal::cpu_package(&thermal::read(root)) {
            temp_max = Some(temp_max.map_or(t, |m| m.max(t)));
        }
    }
    parar.store(true, Ordering::Relaxed);
    for h in trabalhadores {
        let _ = h.join();
    }
    if cancelar.load(Ordering::Relaxed) {
        return DiagnosticResult::cancelled(DiagnosticKind::Cpu, inicio, agora());
    }

    let mut d = vec![
        DiagnosticDetail::new("Núcleos ocupados", threads.to_string(), DiagStatus::Pass),
        DiagnosticDetail::new("Duração", format!("{secs} s"), DiagStatus::Pass),
    ];
    d.push(match temp_max {
        Some(t) => DiagnosticDetail::new(
            "Temperatura máxima do pacote",
            format!("{t:.0} °C"),
            if t >= CPU_TEMP_FALHA {
                DiagStatus::Fail
            } else if t >= CPU_TEMP_AVISO {
                DiagStatus::Warning
            } else {
                DiagStatus::Pass
            },
        ),
        None => DiagnosticDetail::new("Temperatura máxima", "indisponível", DiagStatus::Skipped),
    });
    if !frequencias.is_empty() {
        let media = frequencias.iter().sum::<f64>() / frequencias.len() as f64;
        let maximo = root
            .read_u64("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq")
            .map(|v| v as f64);
        let st = match maximo {
            Some(m) if media < m * 0.5 => DiagStatus::Warning,
            _ => DiagStatus::Pass,
        };
        d.push(DiagnosticDetail::new(
            "Frequência média",
            format!("{:.0} MHz", media / 1000.0),
            st,
        ));
    } else {
        d.push(DiagnosticDetail::new(
            "Frequência média",
            "indisponível",
            DiagStatus::Skipped,
        ));
    }
    let limitou = match (limitacao_antes, limitacao_total(root)) {
        (Some(a), Some(b)) => Some(b.saturating_sub(a)),
        _ => None,
    };
    d.push(match limitou {
        Some(0) => DiagnosticDetail::new("Limitação térmica", "nenhuma", DiagStatus::Pass),
        Some(n) => DiagnosticDetail::new(
            "Limitação térmica",
            format!("{n} eventos"),
            DiagStatus::Warning,
        ),
        None => DiagnosticDetail::new("Limitação térmica", "indisponível", DiagStatus::Skipped),
    });
    let status = DiagStatus::worst_of(d.iter().map(|x| x.status));
    DiagnosticResult::new(
        DiagnosticKind::Cpu,
        inicio,
        agora(),
        resumo("CPU", status),
        d,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn bateria_ausente_e_pulada() {
        let f = Fake::new();
        let r = bateria_check(&f.root, 0);
        assert_eq!(r.status, DiagStatus::Skipped);
    }

    #[test]
    fn bateria_com_saude_baixa_e_estado_incoerente() {
        let f = Fake::new();
        let bat = "/sys/class/power_supply/BAT0";
        f.file(&format!("{bat}/type"), "Battery\n")
            .file(&format!("{bat}/status"), "Discharging\n")
            .file(&format!("{bat}/capacity"), "60\n")
            .file(&format!("{bat}/energy_full"), "30000000\n")
            .file(&format!("{bat}/energy_full_design"), "60000000\n")
            .file(&format!("{bat}/energy_now"), "18000000\n")
            .file(&format!("{bat}/voltage_now"), "11000000\n")
            .file(&format!("{bat}/voltage_min_design"), "11400000\n")
            .file(&format!("{bat}/cycle_count"), "120\n")
            .file("/sys/class/power_supply/AC/type", "Mains\n")
            .file("/sys/class/power_supply/AC/online", "1\n");
        let r = bateria_check(&f.root, 0);
        assert_eq!(r.status, DiagStatus::Fail, "saúde de 50% é falha");
        let saude = r.details.iter().find(|d| d.label == "Saúde").unwrap();
        assert_eq!(saude.status, DiagStatus::Fail);
        let estado = r
            .details
            .iter()
            .find(|d| d.label == "Estado de carga")
            .unwrap();
        assert_eq!(
            estado.status,
            DiagStatus::Warning,
            "na tomada descarregando"
        );
    }

    #[test]
    fn sensor_absurdo_falha() {
        let f = Fake::new();
        f.file("/sys/class/hwmon/hwmon0/name", "coretemp\n")
            .file("/sys/class/hwmon/hwmon0/temp1_input", "250000\n")
            .file("/sys/class/hwmon/hwmon0/temp1_label", "Package id 0\n");
        let r = termicos_check(&f.root, 0);
        assert_eq!(r.status, DiagStatus::Fail);
    }

    #[test]
    fn sem_fio_bloqueio_vira_aviso() {
        let f = Fake::new();
        f.file("/sys/class/rfkill/rfkill0/type", "wlan\n")
            .file("/sys/class/rfkill/rfkill0/soft", "1\n")
            .file("/sys/class/rfkill/rfkill0/hard", "0\n");
        let r = sem_fio_check(&f.root, 0);
        assert_eq!(r.status, DiagStatus::Warning);
        assert!(
            r.details
                .iter()
                .any(|d| d.value.contains("bloqueado por software"))
        );
    }

    #[test]
    fn cpu_curto_sem_sysfs_nao_falha() {
        let f = Fake::new();
        let cancelar = AtomicBool::new(false);
        let r = cpu_stress(&f.root, 1, &cancelar, &mut |_, _| {}, 0);
        assert_ne!(r.status, DiagStatus::Fail);
        assert_eq!(r.kind, DiagnosticKind::Cpu);
    }

    #[test]
    fn cancelamento_da_cpu() {
        let f = Fake::new();
        let cancelar = AtomicBool::new(true);
        let r = cpu_stress(&f.root, 30, &cancelar, &mut |_, _| {}, 0);
        assert_eq!(r.status, DiagStatus::Cancelled);
    }

    #[test]
    fn persistencia_substitui_o_mesmo_tipo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("diagnostics.json");
        let a = DiagnosticResult::new(DiagnosticKind::Thermal, 1, 2, "a", Vec::new());
        let b = DiagnosticResult::new(DiagnosticKind::Thermal, 3, 4, "b", Vec::new());
        salva_em(&path, &a).unwrap();
        salva_em(&path, &b).unwrap();
        let mapa = le_de(&path);
        assert_eq!(mapa.len(), 1);
        assert_eq!(mapa["thermal"].summary, "b");
    }

    #[test]
    fn resumo_por_status() {
        assert!(resumo("Bateria", DiagStatus::Pass).contains("sem problemas"));
        assert!(resumo("Bateria", DiagStatus::Skipped).contains("não foi possível"));
    }
}
