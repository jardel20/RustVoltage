//! Lista de permissão sysfs.
//!
//! O [`Layout`] é descoberto UMA vez, na inicialização, a partir de uma raiz
//! (`/` em produção, uma árvore temporária nos testes). Depois disso, cada
//! [`SettingKey`] só consegue tocar nos arquivos resolvidos aqui; nenhum caminho
//! vem do cliente.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rv_dbus::SettingKey;

/// Arquivos do driver `ideapad_acpi` que o helper escreve, por chave.
fn ideapad_attr(key: SettingKey) -> Option<&'static str> {
    match key {
        SettingKey::ConservationMode => Some("conservation_mode"),
        SettingKey::FnLock => Some("fn_lock"),
        SettingKey::CameraPower => Some("camera_power"),
        SettingKey::UsbCharging => Some("usb_charging"),
        SettingKey::FanMode => Some("fan_mode"),
        _ => None,
    }
}

/// Atributos que identificam o diretório certo do `ideapad_acpi` (o driver também
/// contém `bind`, `unbind`, `module` etc., que não devem ser confundidos com o device).
const IDEAPAD_MARKERS: &[&str] = &[
    "conservation_mode",
    "fn_lock",
    "camera_power",
    "usb_charging",
    "fan_mode",
];

/// Mapa resolvido dos recursos sysfs que o helper pode escrever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Diretório do device `VPC2004:00` (ou equivalente) do `ideapad_acpi`.
    ideapad: Option<PathBuf>,
    /// Diretórios `BAT*` de `power_supply`.
    batteries: Vec<PathBuf>,
    /// Arquivos `energy_performance_preference`, um por política de cpufreq.
    epp: Vec<PathBuf>,
    /// Diretório `intel_pstate`, se existir.
    pstate: Option<PathBuf>,
}

impl Layout {
    /// Descobre os recursos a partir de `root`. Todos os caminhos ficam sob `root`.
    pub fn discover(root: &Path) -> Self {
        // `root.join("sys")` (relativo) em vez de `root.join("/sys")`, que descartaria `root`.
        let sys = root.join("sys");
        let ideapad = find_ideapad(&sys.join("bus/platform/drivers/ideapad_acpi"));
        let batteries = list_dirs(&sys.join("class/power_supply"), |n| n.starts_with("BAT"));
        let cpu = sys.join("devices/system/cpu");
        let epp = list_dirs(&cpu.join("cpufreq"), |n| n.starts_with("policy"))
            .into_iter()
            .map(|dir| dir.join("energy_performance_preference"))
            .filter(|f| f.is_file())
            .collect();
        let pstate = Some(cpu.join("intel_pstate")).filter(|p| p.is_dir());
        Self {
            ideapad,
            batteries,
            epp,
            pstate,
        }
    }

    /// Arquivos que a chave toca. Vazio significa que a chave não existe nesta máquina.
    pub fn files(&self, key: SettingKey) -> Vec<PathBuf> {
        match key {
            SettingKey::ChargeType => self
                .batteries
                .iter()
                .map(|b| b.join("charge_types"))
                .filter(|p| p.is_file())
                .collect(),
            SettingKey::CpuEpp => self.epp.clone(),
            SettingKey::CpuNoTurbo => self.pstate_file("no_turbo"),
            SettingKey::CpuMaxPerfPct => self.pstate_file("max_perf_pct"),
            other => match (&self.ideapad, ideapad_attr(other)) {
                (Some(dir), Some(attr)) => Some(dir.join(attr))
                    .filter(|p| p.is_file())
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            },
        }
    }

    fn pstate_file(&self, name: &str) -> Vec<PathBuf> {
        self.pstate
            .iter()
            .map(|p| p.join(name))
            .filter(|p| p.is_file())
            .collect()
    }

    /// `true` se a chave tem ao menos um arquivo nesta máquina.
    pub fn supports(&self, key: SettingKey) -> bool {
        !self.files(key).is_empty()
    }

    /// Chave usada pelo modo viagem: `charge_types` quando existe, senão `conservation_mode`.
    pub fn travel_key(&self) -> Option<SettingKey> {
        [SettingKey::ChargeType, SettingKey::ConservationMode]
            .into_iter()
            .find(|k| self.supports(*k))
    }

    /// `true` se alguma bateria estiver cheia (`status == Full` ou `capacity >= 100`).
    pub fn batteries_full(&self) -> bool {
        self.batteries.iter().any(|b| {
            let status_full = fs::read_to_string(b.join("status"))
                .map(|s| s.trim() == "Full")
                .unwrap_or(false);
            let capacity_full = fs::read_to_string(b.join("capacity"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some_and(|c| c >= 100);
            status_full || capacity_full
        })
    }

    /// Lê o valor atual da chave a partir do primeiro arquivo.
    pub fn read(&self, key: SettingKey) -> io::Result<String> {
        let files = self.files(key);
        let first = files.first().ok_or_else(|| missing(key))?;
        let raw = fs::read_to_string(first)?;
        if key == SettingKey::ChargeType {
            return parse_charge_types(&raw).map(str::to_owned).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("formato inesperado em charge_types: {raw:?}"),
                )
            });
        }
        Ok(raw.trim().to_owned())
    }

    /// Grava `value` (já validado) em todos os arquivos da chave.
    /// Tenta todos e devolve o primeiro erro, se houver.
    pub fn write(&self, key: SettingKey, value: &str) -> io::Result<()> {
        let files = self.files(key);
        if files.is_empty() {
            return Err(missing(key));
        }
        let mut first_err = None;
        for file in files {
            if let Err(e) = write_attr(&file, value) {
                first_err.get_or_insert(e);
            }
        }
        first_err.map_or(Ok(()), Err)
    }
}

/// Extrai o modo ativo de `charge_types` (`"Fast Standard [Long_Life]"` → `Long_Life`).
pub fn parse_charge_types(raw: &str) -> Option<&str> {
    raw.split_whitespace()
        .find_map(|token| token.strip_prefix('[')?.strip_suffix(']'))
}

fn missing(key: SettingKey) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("atributo de {key} ausente nesta máquina"),
    )
}

/// Escreve sem `O_CREAT`: se o arquivo não existir, falha em vez de criá-lo.
/// `O_TRUNC` é o mesmo que o `>` do shell faz em sysfs e é seguro ali.
fn write_attr(path: &Path, value: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).truncate(true).open(path)?;
    file.write_all(value.as_bytes())
}

/// Subdiretórios de `dir` cujo nome passa em `filter`, ordenados.
fn list_dirs(dir: &Path, filter: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(&filter))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

/// Entre os diretórios do driver, escolhe o que tem algum atributo do ideapad.
/// Symlinks (como `VPC2004:00`) são seguidos por `is_dir`.
fn find_ideapad(driver_dir: &Path) -> Option<PathBuf> {
    list_dirs(driver_dir, |_| true)
        .into_iter()
        .find(|dir| IDEAPAD_MARKERS.iter().any(|m| dir.join(m).is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_types_pega_o_colchetes() {
        assert_eq!(
            parse_charge_types("Fast Standard [Long_Life]\n"),
            Some("Long_Life")
        );
        assert_eq!(parse_charge_types("[Standard] Fast"), Some("Standard"));
        assert_eq!(parse_charge_types("Fast Standard"), None);
    }
}
