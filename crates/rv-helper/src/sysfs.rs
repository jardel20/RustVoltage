//! Lista de permissão sysfs.
//!
//! O [`Layout`] é descoberto UMA vez, na inicialização, a partir de uma raiz
//! (`/` em produção, uma árvore temporária nos testes). Depois disso, cada
//! [`SettingKey`] só consegue tocar nos arquivos resolvidos aqui; nenhum caminho
//! vem do cliente.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use rv_dbus::{SettingKey, firmware};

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

/// Atributo de firmware "Flip to Boot" resolvido na inicialização.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlipAttr {
    /// Arquivo `current_value` do atributo.
    pub current: PathBuf,
    /// Texto que o firmware aceita para "ligado" e "desligado".
    pub on: String,
    pub off: String,
    /// Todos os `possible_values`, para interpretar a leitura.
    pub possible: Vec<String>,
}

/// Mapa resolvido dos recursos sysfs que o helper pode escrever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Raiz usada na descoberta (para ler `/proc/meminfo` e `/sys/block` sob a mesma árvore).
    root: PathBuf,
    /// Diretório do device `VPC2004:00` (ou equivalente) do `ideapad_acpi`.
    ideapad: Option<PathBuf>,
    /// Diretórios `BAT*` de `power_supply`.
    batteries: Vec<PathBuf>,
    /// Todos os diretórios de `power_supply` (para achar o adaptador AC).
    supplies: Vec<PathBuf>,
    /// Arquivos `energy_performance_preference`, um por política de cpufreq.
    epp: Vec<PathBuf>,
    /// Diretório `intel_pstate`, se existir.
    pstate: Option<PathBuf>,
    /// Atributo "Flip to Boot", se o firmware expuser um.
    flip: Option<FlipAttr>,
}

impl Layout {
    /// Descobre os recursos a partir de `root`. Todos os caminhos ficam sob `root`.
    pub fn discover(root: &Path) -> Self {
        // `root.join("sys")` (relativo) em vez de `root.join("/sys")`, que descartaria `root`.
        let sys = root.join("sys");
        let ideapad = find_ideapad(&sys.join("bus/platform/drivers/ideapad_acpi"));
        let batteries = list_dirs(&sys.join("class/power_supply"), |n| n.starts_with("BAT"));
        let supplies = list_dirs(&sys.join("class/power_supply"), |_| true);
        let cpu = sys.join("devices/system/cpu");
        let epp = list_dirs(&cpu.join("cpufreq"), |n| n.starts_with("policy"))
            .into_iter()
            .map(|dir| dir.join("energy_performance_preference"))
            .filter(|f| f.is_file())
            .collect();
        let pstate = Some(cpu.join("intel_pstate")).filter(|p| p.is_dir());
        let flip = find_flip(&sys.join("class/firmware-attributes"));
        Self {
            root: root.to_path_buf(),
            ideapad,
            batteries,
            supplies,
            epp,
            pstate,
            flip,
        }
    }

    /// Raiz da árvore usada na descoberta.
    pub fn root(&self) -> &Path {
        &self.root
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
            SettingKey::FlipToBoot => self.flip.iter().map(|f| f.current.clone()).collect(),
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

    /// Capacidade da primeira bateria, em percentual.
    pub fn capacity(&self) -> Option<f32> {
        let bat = self.batteries.first()?;
        fs::read_to_string(bat.join("capacity"))
            .ok()?
            .trim()
            .parse::<f32>()
            .ok()
    }

    /// Algum adaptador AC está online? Usa o tipo `Mains`; sem arquivo `type`, aceita
    /// nomes `AC*`/`ADP*` (como o `AC` do 83GM).
    pub fn ac_online(&self) -> bool {
        self.supplies.iter().any(|dir| {
            let online = fs::read_to_string(dir.join("online"))
                .map(|s| s.trim() == "1")
                .unwrap_or(false);
            if !online {
                return false;
            }
            match fs::read_to_string(dir.join("type")) {
                Ok(t) => t.trim() == "Mains",
                Err(_) => {
                    let nome = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    nome.starts_with("AC") || nome.starts_with("ADP")
                }
            }
        })
    }

    /// Lê o valor atual da chave a partir do primeiro arquivo.
    pub fn read(&self, key: SettingKey) -> io::Result<String> {
        let files = self.files(key);
        let first = files.first().ok_or_else(|| missing(key))?;
        let raw = fs::read_to_string(first)?;
        match key {
            SettingKey::ChargeType => {
                charge_types_ativo(&raw).map(str::to_owned).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("formato inesperado em charge_types: {raw:?}"),
                    )
                })
            }
            SettingKey::FlipToBoot => {
                let flip = self.flip.as_ref().ok_or_else(|| missing(key))?;
                match firmware::flip_state(&raw, &flip.possible) {
                    Some(true) => Ok("1".into()),
                    Some(false) => Ok("0".into()),
                    None => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("valor de Flip to Boot não reconhecido: {raw:?}"),
                    )),
                }
            }
            _ => Ok(raw.trim().to_owned()),
        }
    }

    /// Grava `value` (já validado) em todos os arquivos da chave.
    /// Tenta todos e devolve o primeiro erro, se houver.
    pub fn write(&self, key: SettingKey, value: &str) -> io::Result<()> {
        let files = self.files(key);
        if files.is_empty() {
            return Err(missing(key));
        }
        let texto = match key {
            SettingKey::FlipToBoot => {
                let flip = self.flip.as_ref().ok_or_else(|| missing(key))?;
                match value {
                    "1" => flip.on.clone(),
                    "0" => flip.off.clone(),
                    outro => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("valor de Flip to Boot inválido: {outro:?}"),
                        ));
                    }
                }
            }
            _ => value.to_owned(),
        };
        let mut first_err = None;
        for file in files {
            if let Err(e) = write_attr(&file, &texto) {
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

/// Como [`parse_charge_types`], mas aceita um valor único sem colchetes (drivers que só
/// devolvem o modo ativo). Para a leitura do helper.
fn charge_types_ativo(raw: &str) -> Option<&str> {
    parse_charge_types(raw).or_else(|| {
        let mut tokens = raw.split_whitespace();
        match (tokens.next(), tokens.next()) {
            (Some(unico), None) => Some(unico),
            _ => None,
        }
    })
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

/// Procura o atributo "Flip to Boot" em `firmware-attributes/*/attributes/*`.
/// Só aceita atributos do tipo `enumeration` cujos valores incluam um par ligado/desligado.
fn find_flip(classe: &Path) -> Option<FlipAttr> {
    for dispositivo in list_dirs(classe, |_| true) {
        for attr in list_dirs(&dispositivo.join("attributes"), |_| true) {
            let nome = attr.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !firmware::is_flip_to_boot(nome) {
                continue;
            }
            let tipo = fs::read_to_string(attr.join("type")).unwrap_or_default();
            if tipo.trim() != "enumeration" {
                continue;
            }
            let Ok(texto) = fs::read_to_string(attr.join("possible_values")) else {
                continue;
            };
            let possible = firmware::parse_possible(&texto);
            let (Some(on), Some(off)) = (
                firmware::flip_value(&possible, true),
                firmware::flip_value(&possible, false),
            ) else {
                continue;
            };
            return Some(FlipAttr {
                current: attr.join("current_value"),
                on,
                off,
                possible,
            });
        }
    }
    None
}

/// Disco de bloco encontrado em `sys/block`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    /// Nome no kernel, ex.: `nvme0n1`, `sda`.
    pub name: String,
    /// Caminho do dispositivo de bloco para leitura bruta, ex.: `/dev/nvme0n1`.
    pub block_path: PathBuf,
    /// Caminho para o smartctl: controlador NVMe (`/dev/nvme0`) ou o próprio disco.
    pub smart_path: PathBuf,
    pub size_bytes: u64,
}

/// Discos (NVMe primeiro, depois SATA e virtio) da árvore `root`. Ordem estável.
pub fn disks(root: &Path) -> Vec<Disk> {
    let bloco = root.join("sys/block");
    let mut nomes: Vec<String> = list_dirs(&bloco, |n| {
        (n.starts_with("nvme") && n.contains('n') && n[4..].contains('n'))
            || n.starts_with("sd")
            || n.starts_with("vd")
    })
    .into_iter()
    .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
    .collect();
    nomes.sort_by_key(|n| (!n.starts_with("nvme"), n.clone()));
    nomes
        .into_iter()
        .filter_map(|name| {
            let setores: u64 = fs::read_to_string(bloco.join(&name).join("size"))
                .ok()?
                .trim()
                .parse()
                .ok()?;
            let smart = if let Some(resto) = name.strip_prefix("nvme") {
                // "nvme0n1" -> controlador "nvme0"
                let controlador = resto.split('n').next().unwrap_or(resto);
                format!("/dev/nvme{controlador}")
            } else {
                format!("/dev/{name}")
            };
            Some(Disk {
                block_path: PathBuf::from(format!("/dev/{name}")),
                smart_path: PathBuf::from(smart),
                size_bytes: setores.saturating_mul(512),
                name,
            })
        })
        .collect()
}

/// `MemAvailable` de `/proc/meminfo` (em KiB), sob a raiz `root`.
pub fn mem_available_kib(root: &Path) -> Option<u64> {
    let texto = fs::read_to_string(root.join("proc/meminfo")).ok()?;
    texto
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse().ok())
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
