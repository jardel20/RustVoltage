//! Saúde do SSD (`SsdHealth`), lida via smartctl pelo helper. Não contém serial.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SsdDevice {
    /// Caminho do controlador ou disco, ex.: `/dev/nvme0` ou `/dev/sda`.
    pub device: String,
    /// `nvme`, `sata` ou `desconhecido`.
    pub protocol: String,
    pub model: String,
    pub capacity_bytes: Option<u64>,
    /// NVMe "percentage used" (0..255, pode passar de 100). SATA: derivado do atributo de vida.
    pub percentage_used: Option<u32>,
    pub available_spare: Option<u32>,
    pub available_spare_threshold: Option<u32>,
    /// Bytes gravados (NVMe: `data_units_written` × 512 000).
    pub data_written_bytes: Option<u64>,
    /// Bytes lidos (NVMe: `data_units_read` × 512 000).
    pub data_read_bytes: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub power_cycles: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
    pub media_errors: Option<u64>,
    pub error_log_entries: Option<u64>,
    pub temperature_c: Option<f32>,
    pub critical_warning: Option<u32>,
    pub smart_passed: Option<bool>,
    /// Motivo quando não foi possível ler este dispositivo.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SsdHealth {
    /// Instante UNIX (s) da leitura.
    pub taken: u64,
    pub devices: Vec<SsdDevice>,
}

/// Bytes de uma "data unit" NVMe (1000 setores de 512 bytes).
pub const NVME_DATA_UNIT_BYTES: u64 = 512_000;
