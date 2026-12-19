//! SMART e leitura de disco, executados pelo helper (root).
//!
//! - `smartctl --json` lê a saúde (NVMe e SATA). Os caminhos vêm da [`crate::Config`].
//! - O autoteste curto usa `smartctl --json -t short`.
//! - [`raw_read`] lê blocos aleatórios do dispositivo bruto com `O_DIRECT`. É somente leitura:
//!   este módulo nunca abre um dispositivo para escrita.
//!
//! Por que `smartctl` e não `nvme-cli`: o `smartctl` lê o log SMART NVMe e roda o autoteste
//! com a mesma interface, e já entrega JSON. O `nvme-cli` ficaria como dependência extra.

use std::alloc::{Layout as AllocLayout, alloc, dealloc};
use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use rv_dbus::ssd::NVME_DATA_UNIT_BYTES;
use rv_dbus::{SsdDevice, SsdHealth};
use serde_json::Value;

use crate::sysfs::Disk;

/// Executa o smartctl com `--json` e devolve o JSON da saída. Ignora o código de saída
/// (o smartctl usa bits para avisos), mas exige JSON válido.
pub fn run_json(smartctl: &Path, args: &[&str]) -> Result<Value, String> {
    let saida = Command::new(smartctl)
        .arg("--json")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("não consegui executar smartctl: {e}"))?;
    serde_json::from_slice::<Value>(&saida.stdout).map_err(|_| {
        let erro = String::from_utf8_lossy(&saida.stderr);
        format!(
            "smartctl não devolveu JSON ({}): {}",
            saida.status,
            erro.trim()
        )
    })
}

/// Bits 0 e 1 de `smartctl.exit_status` indicam que o comando não rodou (erro de linha de
/// comando ou de abertura do dispositivo). Os demais bits são avisos do próprio disco.
fn nao_executou(j: &Value) -> bool {
    j["smartctl"]["exit_status"].as_u64().unwrap_or(0) & 0b11 != 0
}

fn u32_de(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// Interpreta a saída de `smartctl --json -a` para um dispositivo.
pub fn parse_device(j: &Value, device: &str) -> SsdDevice {
    let mut d = SsdDevice {
        device: device.to_owned(),
        protocol: "desconhecido".into(),
        model: j["model_name"].as_str().unwrap_or("").to_owned(),
        capacity_bytes: j["user_capacity"]["bytes"].as_u64(),
        smart_passed: j["smart_status"]["passed"].as_bool(),
        temperature_c: j["temperature"]["current"].as_f64().map(|t| t as f32),
        ..SsdDevice::default()
    };

    if let Some(log) = j.get("nvme_smart_health_information_log") {
        d.protocol = "nvme".into();
        d.percentage_used = u32_de(&log["percentage_used"]);
        d.available_spare = u32_de(&log["available_spare"]);
        d.available_spare_threshold = u32_de(&log["available_spare_threshold"]);
        d.data_written_bytes = log["data_units_written"]
            .as_u64()
            .map(|u| u.saturating_mul(NVME_DATA_UNIT_BYTES));
        d.data_read_bytes = log["data_units_read"]
            .as_u64()
            .map(|u| u.saturating_mul(NVME_DATA_UNIT_BYTES));
        d.power_on_hours = log["power_on_hours"].as_u64();
        d.power_cycles = log["power_cycles"].as_u64();
        d.unsafe_shutdowns = log["unsafe_shutdowns"].as_u64();
        d.media_errors = log["media_errors"].as_u64();
        d.error_log_entries = log["num_err_log_entries"].as_u64();
        d.critical_warning = u32_de(&log["critical_warning"]);
        if d.temperature_c.is_none() {
            d.temperature_c = log["temperature"].as_f64().map(|t| t as f32);
        }
    } else if let Some(tabela) = j["ata_smart_attributes"]["table"].as_array() {
        d.protocol = "sata".into();
        for atributo in tabela {
            let valor_bruto = atributo["raw"]["value"].as_u64();
            let normalizado = atributo["value"].as_u64();
            match atributo["id"].as_u64() {
                // Horas ligadas e ciclos de energia.
                Some(9) => d.power_on_hours = valor_bruto,
                Some(12) => d.power_cycles = valor_bruto,
                // Total de LBAs gravados (setores de 512 bytes).
                Some(241) => d.data_written_bytes = valor_bruto.map(|b| b.saturating_mul(512)),
                // Atributos de vida restante: o valor normalizado cai com o desgaste.
                Some(177 | 202 | 231) => {
                    d.percentage_used = normalizado.map(|v| 100u32.saturating_sub(v as u32));
                }
                _ => {}
            }
        }
    }
    d
}

/// Saúde de um disco. Erros viram `error` no próprio dispositivo, sem derrubar a lista.
pub fn health_of(smartctl: &Path, disk: &Disk) -> SsdDevice {
    let caminho = disk.smart_path.display().to_string();
    let fallback = |motivo: String| SsdDevice {
        device: caminho.clone(),
        protocol: "desconhecido".into(),
        capacity_bytes: Some(disk.size_bytes),
        error: Some(motivo),
        ..SsdDevice::default()
    };
    match run_json(smartctl, &["-a", &caminho]) {
        Err(motivo) => fallback(motivo),
        Ok(j) => {
            let d = parse_device(&j, &caminho);
            if nao_executou(&j) && d.protocol == "desconhecido" {
                return fallback("smartctl não conseguiu abrir o dispositivo".into());
            }
            if d.protocol == "desconhecido" && d.model.is_empty() {
                return fallback("sem dados SMART neste dispositivo".into());
            }
            d
        }
    }
}

/// Saúde de todos os discos encontrados.
pub fn health(smartctl: &Path, discos: &[Disk], taken: u64) -> SsdHealth {
    SsdHealth {
        taken,
        devices: discos.iter().map(|d| health_of(smartctl, d)).collect(),
    }
}

/// Dispara o autoteste curto. Erro se o smartctl não conseguir iniciar.
pub fn start_short_test(smartctl: &Path, device: &str) -> Result<(), String> {
    let j = run_json(smartctl, &["-t", "short", device])?;
    if nao_executou(&j) {
        return Err("smartctl não iniciou o autoteste".into());
    }
    Ok(())
}

/// `true` enquanto o autoteste roda.
pub fn test_running(j: &Value) -> bool {
    let nvme = j["nvme_self_test_log"]["current_self_test_operation"]["value"]
        .as_u64()
        .is_some_and(|v| v != 0);
    let status = &j["ata_smart_data"]["self_test"]["status"];
    let ata = status["remaining_percent"].is_u64()
        || status["string"]
            .as_str()
            .is_some_and(|s| s.to_ascii_lowercase().contains("in progress"));
    nvme || ata
}

/// Resultado do autoteste mais recente: `Some(true)` passou, `Some(false)` falhou,
/// `None` se o log não traz essa informação.
pub fn test_result(j: &Value) -> Option<bool> {
    if let Some(entrada) = j["nvme_self_test_log"]["table"]
        .as_array()
        .and_then(|t| t.first())
    {
        return entrada["self_test_result"]["value"]
            .as_u64()
            .map(|v| v == 0);
    }
    j["ata_smart_self_test_log"]["standard"]["table"]
        .as_array()
        .and_then(|t| t.first())
        .and_then(|e| e["status"]["passed"].as_bool())
}

/// Relatório da leitura bruta.
#[derive(Debug, Clone, PartialEq)]
pub struct RawReport {
    pub bytes: u64,
    pub errors: u64,
    pub mib_per_s: f64,
    /// `false` se o sistema não aceitou `O_DIRECT` e a leitura caiu para o cache.
    pub direct: bool,
}

const RAW_CHUNK: u64 = 1024 * 1024;
const RAW_ALIGN: usize = 4096;

/// Buffer alinhado a 4096 bytes, exigido por `O_DIRECT`.
struct Alinhado {
    ptr: *mut u8,
    layout: AllocLayout,
}

impl Alinhado {
    fn new(tamanho: usize) -> Self {
        let layout = AllocLayout::from_size_align(tamanho, RAW_ALIGN).expect("layout válido");
        // SAFETY: `layout` tem tamanho > 0 e alinhamento válido; o ponteiro é checado abaixo.
        let ptr = unsafe { alloc(layout) };
        assert!(!ptr.is_null(), "sem memória para o buffer de leitura");
        Self { ptr, layout }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` aponta para `layout.size()` bytes válidos, exclusivos deste objeto.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}

impl Drop for Alinhado {
    fn drop(&mut self) {
        // SAFETY: `ptr` foi obtido com este mesmo `layout` em `new`.
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

/// Lê `orcamento` bytes em blocos de 1 MiB em posições aleatórias (somente leitura).
/// `progresso(lidos, total)` é chamado a cada bloco. Para cedo se `cancelar` for `true`.
pub fn raw_read(
    path: &Path,
    tamanho: u64,
    orcamento: u64,
    semente: u64,
    progresso: &mut dyn FnMut(u64, u64),
    cancelar: &AtomicBool,
) -> io::Result<RawReport> {
    if tamanho < RAW_ALIGN as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dispositivo vazio",
        ));
    }
    let (arquivo, direto) = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)
    {
        Ok(f) => (f, true),
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {
            (OpenOptions::new().read(true).open(path)?, false)
        }
        Err(e) => return Err(e),
    };
    let bloco = RAW_CHUNK.min(tamanho / RAW_ALIGN as u64 * RAW_ALIGN as u64) as usize;
    let mut buf = Alinhado::new(bloco);
    let posicoes = (tamanho - bloco as u64) / RAW_ALIGN as u64;
    let mut estado = semente | 1;
    let mut bytes = 0u64;
    let mut erros = 0u64;
    let inicio = Instant::now();
    while bytes < orcamento && !cancelar.load(Ordering::Relaxed) {
        // xorshift64: posição aleatória alinhada a 4096 bytes.
        estado ^= estado << 13;
        estado ^= estado >> 7;
        estado ^= estado << 17;
        let deslocamento = (estado % (posicoes + 1)) * RAW_ALIGN as u64;
        match arquivo.read_at(buf.as_mut_slice(), deslocamento) {
            Ok(n) if n == bloco => bytes += n as u64,
            Ok(n) => {
                // Leitura curta: conta como erro, mas o que veio já é tráfego.
                bytes += n as u64;
                erros += 1;
            }
            Err(_) => erros += 1,
        }
        progresso(bytes.min(orcamento), orcamento);
        if erros > 100 {
            break;
        }
    }
    let segundos = inicio.elapsed().as_secs_f64().max(1e-6);
    Ok(RawReport {
        bytes,
        errors: erros,
        mib_per_s: bytes as f64 / 1_048_576.0 / segundos,
        direct: direto,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    const NVME: &str = r#"{
        "smartctl": {"exit_status": 0},
        "model_name": "Modelo Ficticio 512",
        "user_capacity": {"bytes": 512110190592},
        "smart_status": {"passed": true},
        "temperature": {"current": 38},
        "nvme_smart_health_information_log": {
            "critical_warning": 0, "temperature": 38,
            "available_spare": 100, "available_spare_threshold": 10,
            "percentage_used": 3,
            "data_units_read": 1000, "data_units_written": 2000,
            "power_cycles": 77, "power_on_hours": 1500,
            "unsafe_shutdowns": 4, "media_errors": 0, "num_err_log_entries": 0
        },
        "nvme_self_test_log": {"current_self_test_operation": {"value": 0}, "table": [
            {"self_test_result": {"value": 0, "string": "Completed without error"}}
        ]}
    }"#;

    const SATA: &str = r#"{
        "smartctl": {"exit_status": 0},
        "model_name": "SSD Ficticio SATA",
        "user_capacity": {"bytes": 256060514304},
        "smart_status": {"passed": true},
        "ata_smart_attributes": {"table": [
            {"id": 9, "name": "Power_On_Hours", "value": 99, "raw": {"value": 900}},
            {"id": 12, "name": "Power_Cycle_Count", "value": 99, "raw": {"value": 55}},
            {"id": 177, "name": "Wear_Leveling_Count", "value": 92, "raw": {"value": 8}},
            {"id": 241, "name": "Total_LBAs_Written", "value": 99, "raw": {"value": 1000}}
        ]},
        "ata_smart_self_test_log": {"standard": {"table": [
            {"status": {"passed": true}}
        ]}}
    }"#;

    #[test]
    fn nvme_converte_unidades() {
        let j: Value = serde_json::from_str(NVME).unwrap();
        let d = parse_device(&j, "/dev/nvme0");
        assert_eq!(d.protocol, "nvme");
        assert_eq!(d.percentage_used, Some(3));
        assert_eq!(d.data_written_bytes, Some(2000 * 512_000));
        assert_eq!(d.data_read_bytes, Some(1000 * 512_000));
        assert_eq!(d.media_errors, Some(0));
        assert_eq!(d.smart_passed, Some(true));
        assert_eq!(d.temperature_c, Some(38.0));
        assert!(d.error.is_none());
    }

    #[test]
    fn sata_usa_atributos() {
        let j: Value = serde_json::from_str(SATA).unwrap();
        let d = parse_device(&j, "/dev/sda");
        assert_eq!(d.protocol, "sata");
        assert_eq!(d.percentage_used, Some(8));
        assert_eq!(d.power_on_hours, Some(900));
        assert_eq!(d.power_cycles, Some(55));
        assert_eq!(d.data_written_bytes, Some(1000 * 512));
        assert_eq!(test_result(&j), Some(true));
    }

    #[test]
    fn autoteste_em_andamento_e_resultado() {
        let mut j: Value = serde_json::from_str(NVME).unwrap();
        assert!(!test_running(&j));
        assert_eq!(test_result(&j), Some(true));
        j["nvme_self_test_log"]["current_self_test_operation"]["value"] = Value::from(1);
        assert!(test_running(&j));
        let sem_log: Value = serde_json::json!({});
        assert_eq!(test_result(&sem_log), None);
    }

    #[test]
    fn leitura_bruta_em_arquivo_comum() {
        let dir = tempfile::tempdir().unwrap();
        let caminho = dir.path().join("disco.bin");
        std::fs::write(&caminho, vec![7u8; 4 * 1024 * 1024]).unwrap();
        let cancelar = AtomicBool::new(false);
        let mut ultimo = 0;
        let r = raw_read(
            &caminho,
            4 * 1024 * 1024,
            3 * 1024 * 1024,
            42,
            &mut |lidos, _| ultimo = lidos,
            &cancelar,
        )
        .unwrap();
        assert_eq!(r.errors, 0);
        assert!(r.bytes >= 3 * 1024 * 1024);
        assert_eq!(ultimo, 3 * 1024 * 1024);
    }

    #[test]
    fn leitura_bruta_respeita_cancelamento() {
        let dir = tempfile::tempdir().unwrap();
        let caminho = dir.path().join("disco.bin");
        std::fs::write(&caminho, vec![1u8; 2 * 1024 * 1024]).unwrap();
        let cancelar = AtomicBool::new(true);
        let r = raw_read(
            &caminho,
            2 * 1024 * 1024,
            1 << 30,
            1,
            &mut |_, _| {},
            &cancelar,
        )
        .unwrap();
        assert_eq!(r.bytes, 0);
    }
}
