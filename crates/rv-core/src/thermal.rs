//! Temperaturas via hwmon (`/sys/class/hwmon/hwmon*/temp*_input`), com rótulos em pt-BR.
use serde::{Deserialize, Serialize};

use crate::sysfs::SysfsRoot;

const HWMON: &str = "/sys/class/hwmon";
/// Rótulo usado para a temperatura do pacote da CPU (ver [`cpu_package`]).
pub const CPU_PACKAGE_LABEL: &str = "CPU (pacote)";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sensor {
    /// Rótulo legível ("CPU Package", "NVMe", "Bateria", ...).
    pub label: String,
    pub celsius: f32,
    pub critical: Option<f32>,
}

/// Lê todos os sensores de temperatura do hwmon. Sensores sem leitura são omitidos.
pub fn read(root: &SysfsRoot) -> Vec<Sensor> {
    let mut out = Vec::new();
    for chip in root.dirs_matching(HWMON, "hwmon", "") {
        let nome = root.read_string(chip.join("name")).unwrap_or_default();
        for arquivo in root.list_dir(&chip) {
            let Some(indice) = arquivo
                .strip_prefix("temp")
                .and_then(|r| r.strip_suffix("_input"))
                .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            else {
                continue;
            };
            let Some(milli) = root.read_f32(chip.join(&arquivo)) else {
                continue;
            };
            let bruto = root.read_string(chip.join(format!("temp{indice}_label")));
            out.push(Sensor {
                label: rotulo(&nome, bruto.as_deref(), indice),
                celsius: milli / 1000.0,
                critical: root
                    .read_f32(chip.join(format!("temp{indice}_crit")))
                    .map(|c| c / 1000.0),
            });
        }
    }
    out
}

/// Traduz o par (nome do chip, rótulo bruto) para um nome legível.
fn rotulo(chip: &str, bruto: Option<&str>, indice: &str) -> String {
    let bruto = bruto.unwrap_or("").trim();
    match chip {
        "coretemp" | "k10temp" | "zenpower" => {
            if let Some(n) = bruto.strip_prefix("Core ") {
                format!("Núcleo {n}")
            } else if bruto.starts_with("Package")
                || bruto.starts_with("Tdie")
                || bruto.starts_with("Tctl")
            {
                CPU_PACKAGE_LABEL.to_owned()
            } else {
                format!("CPU ({})", if bruto.is_empty() { indice } else { bruto })
            }
        }
        "nvme" => {
            if bruto.is_empty() || bruto == "Composite" {
                "SSD NVMe".to_owned()
            } else {
                format!("SSD NVMe ({})", bruto.to_lowercase())
            }
        }
        "acpitz" => "Zona térmica ACPI".to_owned(),
        "iwlwifi_1" | "iwlwifi" => "Wi-Fi".to_owned(),
        "amdgpu" | "i915" | "nouveau" | "radeon" | "xe" => "GPU".to_owned(),
        c if c.starts_with("BAT") => "Bateria".to_owned(),
        _ if !bruto.is_empty() => bruto.to_owned(),
        _ => format!("{chip} {indice}"),
    }
}

/// Temperatura do pacote da CPU; sem sensor de pacote, o maior núcleo.
pub fn cpu_package(sensors: &[Sensor]) -> Option<f32> {
    sensors
        .iter()
        .find(|s| s.label == CPU_PACKAGE_LABEL)
        .map(|s| s.celsius)
        .or_else(|| {
            sensors
                .iter()
                .filter(|s| s.label.starts_with("Núcleo "))
                .map(|s| s.celsius)
                .reduce(f32::max)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn rotulos_e_leitura() {
        let f = Fake::new();
        let cpu = "/sys/class/hwmon/hwmon3";
        f.file(&format!("{cpu}/name"), "coretemp\n")
            .file(&format!("{cpu}/temp1_input"), "61000\n")
            .file(&format!("{cpu}/temp1_label"), "Package id 0\n")
            .file(&format!("{cpu}/temp1_crit"), "100000\n")
            .file(&format!("{cpu}/temp2_input"), "58500\n")
            .file(&format!("{cpu}/temp2_label"), "Core 0\n")
            .file(&format!("{cpu}/temp9_label"), "sem leitura\n");
        let nvme = "/sys/class/hwmon/hwmon1";
        f.file(&format!("{nvme}/name"), "nvme\n")
            .file(&format!("{nvme}/temp1_input"), "39850\n");
        f.file("/sys/class/hwmon/hwmon2/name", "BAT0\n")
            .file("/sys/class/hwmon/hwmon2/temp1_input", "30000\n");

        let s = read(&f.root);
        assert_eq!(s.len(), 4);
        let pacote = s.iter().find(|x| x.label == CPU_PACKAGE_LABEL).unwrap();
        assert!((pacote.celsius - 61.0).abs() < 1e-3);
        assert_eq!(pacote.critical, Some(100.0));
        assert!(s.iter().any(|x| x.label == "Núcleo 0"));
        assert!(
            s.iter()
                .any(|x| x.label == "SSD NVMe" && x.critical.is_none())
        );
        assert!(s.iter().any(|x| x.label == "Bateria"));
        assert_eq!(cpu_package(&s), Some(61.0));
    }

    #[test]
    fn pacote_cai_para_maior_nucleo() {
        let s = vec![
            Sensor {
                label: "Núcleo 0".into(),
                celsius: 50.0,
                critical: None,
            },
            Sensor {
                label: "Núcleo 1".into(),
                celsius: 70.0,
                critical: None,
            },
        ];
        assert_eq!(cpu_package(&s), Some(70.0));
        assert_eq!(cpu_package(&[]), None);
    }
}
