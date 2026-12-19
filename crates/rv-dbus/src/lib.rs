//! Contrato D-Bus entre o helper privilegiado (`rustvoltage-helper`), a GUI e a CLI.
//!
//! Tudo o que atravessa o barramento é definido aqui: nome do serviço, caminho do
//! objeto, chaves de configuração permitidas, validação de valores e ações polkit.
//! O helper NUNCA recebe caminhos de arquivo do cliente — só uma [`SettingKey`] e um
//! valor que passa por [`SettingKey::validate`].

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Nome do serviço no barramento do sistema.
pub const BUS_NAME: &str = "org.rustvoltage.Helper";
/// Caminho do objeto exportado pelo helper.
pub const OBJECT_PATH: &str = "/org/rustvoltage/Helper";
/// Nome da interface (versionado: mudanças incompatíveis viram `Helper2`).
pub const INTERFACE: &str = "org.rustvoltage.Helper1";

/// Ações polkit (arquivo `org.rustvoltage.policy`).
pub mod polkit {
    /// Modo de carga, conservação e modo viagem.
    pub const BATTERY: &str = "org.rustvoltage.battery";
    /// Fn Lock, câmera, carregamento USB, ventilador.
    pub const DEVICES: &str = "org.rustvoltage.devices";
    /// Ajustes avançados de CPU (EPP, turbo, teto de desempenho).
    pub const CPU: &str = "org.rustvoltage.cpu";
}

/// Valores válidos para [`SettingKey::ChargeType`] (espelham `charge_types` do kernel).
pub const CHARGE_TYPES: &[&str] = &["Fast", "Standard", "Long_Life"];

/// Valores válidos para [`SettingKey::CpuEpp`] (`energy_performance_preference`).
pub const CPU_EPP_VALUES: &[&str] = &[
    "default",
    "performance",
    "balance_performance",
    "balance_power",
    "power",
];

/// Chaves de configuração que o helper sabe escrever. Cada uma mapeia, no helper,
/// para um conjunto fixo de arquivos sysfs (lista de permissão).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SettingKey {
    /// `/sys/class/power_supply/BAT*/charge_types` — "Fast" | "Standard" | "Long_Life".
    ChargeType,
    /// `ideapad_acpi/*/conservation_mode` — "0" | "1" (fallback quando não há `charge_types`).
    ConservationMode,
    /// `ideapad_acpi/*/fn_lock` — "0" | "1".
    FnLock,
    /// `ideapad_acpi/*/camera_power` — "0" | "1".
    CameraPower,
    /// `ideapad_acpi/*/usb_charging` — "0" | "1".
    UsbCharging,
    /// `ideapad_acpi/*/fan_mode` — inteiro "0".."4" (semântica depende do firmware).
    FanMode,
    /// `cpufreq/policy*/energy_performance_preference` — ver [`CPU_EPP_VALUES`].
    CpuEpp,
    /// `intel_pstate/no_turbo` — "0" | "1".
    CpuNoTurbo,
    /// `intel_pstate/max_perf_pct` — inteiro "10".."100".
    CpuMaxPerfPct,
}

impl SettingKey {
    pub const ALL: &'static [SettingKey] = &[
        SettingKey::ChargeType,
        SettingKey::ConservationMode,
        SettingKey::FnLock,
        SettingKey::CameraPower,
        SettingKey::UsbCharging,
        SettingKey::FanMode,
        SettingKey::CpuEpp,
        SettingKey::CpuNoTurbo,
        SettingKey::CpuMaxPerfPct,
    ];

    /// Identificador estável usado no barramento e nos arquivos de estado.
    pub const fn as_str(self) -> &'static str {
        match self {
            SettingKey::ChargeType => "charge_type",
            SettingKey::ConservationMode => "conservation_mode",
            SettingKey::FnLock => "fn_lock",
            SettingKey::CameraPower => "camera_power",
            SettingKey::UsbCharging => "usb_charging",
            SettingKey::FanMode => "fan_mode",
            SettingKey::CpuEpp => "cpu_epp",
            SettingKey::CpuNoTurbo => "cpu_no_turbo",
            SettingKey::CpuMaxPerfPct => "cpu_max_perf_pct",
        }
    }

    /// Ação polkit exigida para escrever esta chave.
    pub const fn polkit_action(self) -> &'static str {
        match self {
            SettingKey::ChargeType | SettingKey::ConservationMode => polkit::BATTERY,
            SettingKey::FnLock
            | SettingKey::CameraPower
            | SettingKey::UsbCharging
            | SettingKey::FanMode => polkit::DEVICES,
            SettingKey::CpuEpp | SettingKey::CpuNoTurbo | SettingKey::CpuMaxPerfPct => polkit::CPU,
        }
    }

    /// Valida e normaliza um valor recebido. Retorna o texto exato a gravar no sysfs.
    pub fn validate(self, value: &str) -> Result<String, InvalidValue> {
        let v = value.trim();
        let err = || InvalidValue {
            key: self,
            value: value.to_owned(),
        };
        match self {
            SettingKey::ChargeType => CHARGE_TYPES
                .iter()
                .find(|c| c.eq_ignore_ascii_case(v))
                .map(|c| (*c).to_owned())
                .ok_or_else(err),
            SettingKey::ConservationMode
            | SettingKey::FnLock
            | SettingKey::CameraPower
            | SettingKey::UsbCharging
            | SettingKey::CpuNoTurbo => match v {
                "0" | "false" | "off" => Ok("0".into()),
                "1" | "true" | "on" => Ok("1".into()),
                _ => Err(err()),
            },
            SettingKey::FanMode => match v.parse::<u8>() {
                Ok(n) if n <= 4 => Ok(n.to_string()),
                _ => Err(err()),
            },
            SettingKey::CpuEpp => CPU_EPP_VALUES
                .iter()
                .find(|c| **c == v)
                .map(|c| (*c).to_owned())
                .ok_or_else(err),
            SettingKey::CpuMaxPerfPct => match v.parse::<u8>() {
                Ok(n) if (10..=100).contains(&n) => Ok(n.to_string()),
                _ => Err(err()),
            },
        }
    }
}

impl fmt::Display for SettingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SettingKey {
    type Err = UnknownKey;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        SettingKey::ALL
            .iter()
            .copied()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| UnknownKey(s.to_owned()))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("chave desconhecida: {0}")]
pub struct UnknownKey(pub String);

#[derive(Debug, thiserror::Error)]
#[error("valor inválido para {key}: {value:?}")]
pub struct InvalidValue {
    pub key: SettingKey,
    pub value: String,
}

/// Erros D-Bus que o helper devolve (nomes `org.rustvoltage.Helper1.Error.*`).
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.rustvoltage.Helper1.Error")]
pub enum HelperError {
    #[zbus(error)]
    ZBus(zbus::Error),
    /// Chave desconhecida ou não suportada nesta máquina.
    Unsupported(String),
    /// Valor fora da lista de permissão.
    InvalidValue(String),
    /// polkit negou (ou o usuário cancelou a autenticação).
    NotAuthorized(String),
    /// Falha de E/S ao gravar no sysfs.
    Io(String),
}

/// Proxy do helper. A implementação do servidor (em `rv-helper`) deve expor
/// exatamente estes métodos/sinais/propriedades.
///
/// Semântica:
/// - `capabilities()`: chaves (`SettingKey::as_str`) suportadas NESTA máquina.
/// - `get(key)`: valor atual lido do sysfs.
/// - `set(key, value)`: valida, pede polkit com a ação de `key`, grava, persiste o
///   estado desejado (para reaplicar no boot/resume) e emite `setting_changed`.
/// - `start_travel_mode(hours)`: troca para carga completa ("Standard", ou
///   conservação desligada) e volta ao modo anterior quando a bateria chegar a 100%
///   ou após `hours` horas (0 = só quando encher). Exige `polkit::BATTERY`.
/// - `stop_travel_mode()`: restaura o modo anterior imediatamente.
/// - `travel_mode_until`: 0 = inativo; senão timestamp UNIX (s) do limite (u64::MAX =
///   até encher).
#[zbus::proxy(
    interface = "org.rustvoltage.Helper1",
    default_service = "org.rustvoltage.Helper",
    default_path = "/org/rustvoltage/Helper"
)]
pub trait Helper {
    fn capabilities(&self) -> zbus::Result<Vec<String>>;
    fn get(&self, key: &str) -> zbus::Result<String>;
    fn set(&self, key: &str, value: &str) -> zbus::Result<()>;
    fn start_travel_mode(&self, hours: u32) -> zbus::Result<()>;
    fn stop_travel_mode(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn setting_changed(&self, key: &str, value: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn version(&self) -> zbus::Result<String>;
    #[zbus(property)]
    fn travel_mode_until(&self) -> zbus::Result<u64>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keys() {
        for k in SettingKey::ALL {
            assert_eq!(k.as_str().parse::<SettingKey>().unwrap(), *k);
        }
    }

    #[test]
    fn validation() {
        assert_eq!(
            SettingKey::ChargeType.validate("long_life").unwrap(),
            "Long_Life"
        );
        assert!(SettingKey::ChargeType.validate("../../etc").is_err());
        assert_eq!(SettingKey::FnLock.validate("on").unwrap(), "1");
        assert!(SettingKey::CpuMaxPerfPct.validate("5").is_err());
        assert!(SettingKey::CpuEpp.validate("power\n").is_ok());
    }
}
