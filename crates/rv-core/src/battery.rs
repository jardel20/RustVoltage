//! Bateria e carregador (`/sys/class/power_supply`).
//!
//! # Conservação de bateria × `charge_types` (pesquisa no driver do kernel)
//!
//! Fonte: `drivers/platform/x86/lenovo/ideapad-laptop.c` na tag v7.3 do torvalds/linux
//! (https://raw.githubusercontent.com/torvalds/linux/v7.3/drivers/platform/x86/lenovo/ideapad-laptop.c).
//! Evidência ao vivo nesta máquina (kernel 7.3.9): `conservation_mode` = 1 e
//! `BAT0/charge_types` = `Fast Standard [Long_Life]`, ou seja, os dois concordam.
//!
//! Conclusão: **são o mesmo recurso de firmware**, expostos em duas interfaces. Os dois
//! usam o mesmo método ACPI `SBMC` (`SBMC_CONSERVATION_ON` = 3, `SBMC_CONSERVATION_OFF` = 5):
//! - `conservation_mode` (atributo do ideapad_acpi, marcado como deprecado no próprio
//!   driver: "see charge_types"). Lê `GBMD` e escreve `SBMC` (1 = ligar, 0 = desligar).
//! - `charge_types` da bateria (extensão `ideapad_battery_ext_v1`/`v2`):
//!   `Long_Life` → `SBMC_CONSERVATION_ON`; `Standard` → conservação e Rapid Charge desligados;
//!   `Fast` (só em máquinas com Rapid Charge, `v2`) → conservação OFF e `SBMC_RAPID_CHARGE_ON`.
//!
//! Logo, `charge_types=Long_Life` equivale a `conservation_mode=1`, e `Standard` equivale a
//! `conservation_mode=0` (sem Rapid Charge). Na leitura, `charge_types` reporta `Long_Life`
//! quando o bit de conservação está ativo e `Fast` quando Rapid Charge está ativo; o
//! `conservation_mode` ignora o Rapid Charge. Por isso este módulo prefere `charge_types`
//! quando existe e só usa `conservation_mode` como fallback (ver `Capabilities`).
//!
//! Unidades do sysfs: energia em µWh, potência em µW, tensão em µV.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::sysfs::{SysfsRoot, parse_bracketed};

const POWER_SUPPLY: &str = "/sys/class/power_supply";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChargeStatus {
    Charging,
    Discharging,
    Full,
    NotCharging,
    Unknown,
}

impl ChargeStatus {
    fn parse(s: &str) -> Self {
        match s {
            "Charging" => Self::Charging,
            "Discharging" => Self::Discharging,
            "Full" => Self::Full,
            "Not charging" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatteryInfo {
    pub name: String, // "BAT0"
    pub percent: f32, // capacity
    pub status: ChargeStatus,
    pub energy_now_wh: f32,
    pub energy_full_wh: f32,
    pub energy_full_design_wh: f32,
    /// energy_full / energy_full_design * 100 (0.0 quando não é possível calcular)
    pub health_percent: f32,
    pub cycle_count: Option<u32>,
    /// Positivo = descarregando/consumindo (W). O sysfs expõe a magnitude de `power_now`.
    pub power_w: f32,
    pub voltage_v: f32,
    pub voltage_min_design_v: f32,
    /// Estimativa em minutos (até vazio ou até cheio), se calculável.
    pub time_remaining_min: Option<u32>,
    pub technology: String,
    pub manufacturer: String,
    pub model: String,
    pub serial: String,
    /// Modo de carga atual ("Fast"/"Standard"/"Long_Life") se `charge_types` existir.
    pub charge_type: Option<String>,
    pub conservation_mode: Option<bool>,
    pub ac_online: bool,
}

/// Diretório da primeira bateria (`BAT*`), se houver.
pub fn battery_dir(root: &SysfsRoot) -> Option<PathBuf> {
    root.dirs_matching(POWER_SUPPLY, "BAT", "")
        .into_iter()
        .next()
}

/// Algum adaptador AC (tipo `Mains`, em geral `ADP*`/`AC`) está online?
pub fn ac_online(root: &SysfsRoot) -> bool {
    root.list_dir(POWER_SUPPLY).iter().any(|name| {
        let dir = Path::new(POWER_SUPPLY).join(name);
        root.read_string(dir.join("type")).as_deref() == Some("Mains")
            && root.read_u64(dir.join("online")) == Some(1)
    })
}

/// Lê energia (Wh) de `energy_<sufixo>` ou, na falta, converte `charge_<sufixo>` (µAh)
/// usando a tensão atual.
fn energy_wh(root: &SysfsRoot, dir: &Path, sufixo: &str, tensao_uv: Option<f32>) -> Option<f32> {
    if let Some(uwh) = root.read_f32(dir.join(format!("energy_{sufixo}"))) {
        return Some(uwh / 1e6);
    }
    let uah = root.read_f32(dir.join(format!("charge_{sufixo}")))?;
    Some(uah * tensao_uv? / 1e12)
}

/// Lê a bateria principal. `Ok(None)` quando a máquina não tem bateria.
pub fn read(root: &SysfsRoot) -> Result<Option<BatteryInfo>> {
    let Some(dir) = battery_dir(root) else {
        return Ok(None);
    };
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let voltage_v_raw = root.read_f32(dir.join("voltage_now"));
    let energy_now_wh = energy_wh(root, &dir, "now", voltage_v_raw).unwrap_or(0.0);
    let energy_full_wh = energy_wh(root, &dir, "full", voltage_v_raw).unwrap_or(0.0);
    let energy_full_design_wh = energy_wh(root, &dir, "full_design", voltage_v_raw).unwrap_or(0.0);
    let health_percent = if energy_full_design_wh > 0.0 {
        energy_full_wh / energy_full_design_wh * 100.0
    } else {
        0.0
    };

    let status = root
        .read_string(dir.join("status"))
        .map(|s| ChargeStatus::parse(&s))
        .unwrap_or(ChargeStatus::Unknown);

    // power_now (µW) ou, na falta, current_now (µA) * tensão.
    let power_w = match root.read_f32(dir.join("power_now")) {
        Some(uw) => uw / 1e6,
        None => match (root.read_f32(dir.join("current_now")), voltage_v_raw) {
            (Some(ua), Some(uv)) => ua * uv / 1e12,
            _ => 0.0,
        },
    }
    .abs();

    let time_remaining_min = if power_w > 0.1 {
        let horas = match status {
            ChargeStatus::Discharging => Some(energy_now_wh / power_w),
            ChargeStatus::Charging => Some((energy_full_wh - energy_now_wh).max(0.0) / power_w),
            _ => None,
        };
        horas.map(|h| (h * 60.0).round() as u32)
    } else {
        None
    };

    let (charge_type, conservation_mode) = read_charge_mode(root, &dir);

    Ok(Some(BatteryInfo {
        percent: root.read_f32(dir.join("capacity")).unwrap_or(0.0),
        status,
        energy_now_wh,
        energy_full_wh,
        energy_full_design_wh,
        health_percent,
        cycle_count: root
            .read_u64(dir.join("cycle_count"))
            .and_then(|c| u32::try_from(c).ok()),
        power_w,
        voltage_v: voltage_v_raw.unwrap_or(0.0) / 1e6,
        voltage_min_design_v: root.read_f32(dir.join("voltage_min_design")).unwrap_or(0.0) / 1e6,
        time_remaining_min,
        technology: root.read_string(dir.join("technology")).unwrap_or_default(),
        manufacturer: root
            .read_string(dir.join("manufacturer"))
            .unwrap_or_default(),
        model: root.read_string(dir.join("model_name")).unwrap_or_default(),
        serial: root
            .read_string(dir.join("serial_number"))
            .unwrap_or_default(),
        charge_type,
        conservation_mode,
        ac_online: ac_online(root),
        name,
    }))
}

/// Modo de carga: `charge_types` da bateria (preferido) e, sem ele, `conservation_mode`
/// do ideapad_acpi (ver comentário no topo do módulo).
fn read_charge_mode(root: &SysfsRoot, dir: &Path) -> (Option<String>, Option<bool>) {
    if let Some(texto) = root.read_string(dir.join("charge_types")) {
        let (_, ativo) = parse_bracketed(&texto);
        return (ativo, None);
    }
    let conservacao = root
        .find_ideapad_device()
        .and_then(|d| root.read_u64(d.join("conservation_mode")))
        .map(|v| v == 1);
    (None, conservacao)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    fn bateria_base(f: &Fake) {
        let b = "/sys/class/power_supply/BAT0";
        f.file(&format!("{b}/type"), "Battery\n")
            .file(&format!("{b}/capacity"), "80\n")
            .file(&format!("{b}/status"), "Discharging\n")
            .file(&format!("{b}/energy_now"), "40000000\n") // 40 Wh
            .file(&format!("{b}/energy_full"), "50000000\n") // 50 Wh
            .file(&format!("{b}/energy_full_design"), "60000000\n") // 60 Wh
            .file(&format!("{b}/power_now"), "20000000\n") // 20 W
            .file(&format!("{b}/voltage_now"), "15000000\n") // 15 V
            .file(&format!("{b}/voltage_min_design"), "11000000\n")
            .file(&format!("{b}/cycle_count"), "120\n")
            .file(&format!("{b}/technology"), "Li-poly\n")
            .file(&format!("{b}/manufacturer"), "ACME\n")
            .file(&format!("{b}/model_name"), "L21M3PG1\n")
            .file(&format!("{b}/serial_number"), "123\n");
        f.file("/sys/class/power_supply/ADP1/type", "Mains\n")
            .file("/sys/class/power_supply/ADP1/online", "0\n");
    }

    #[test]
    fn sem_bateria_devolve_none() {
        let f = Fake::new();
        assert!(read(&f.root).unwrap().is_none());
    }

    #[test]
    fn le_bateria_descarregando() {
        let f = Fake::new();
        bateria_base(&f);
        let b = read(&f.root).unwrap().unwrap();
        assert_eq!(b.name, "BAT0");
        assert_eq!(b.percent, 80.0);
        assert_eq!(b.status, ChargeStatus::Discharging);
        assert!((b.energy_now_wh - 40.0).abs() < 1e-3);
        assert!((b.health_percent - 83.33).abs() < 0.1);
        assert!((b.power_w - 20.0).abs() < 1e-3);
        assert!((b.voltage_v - 15.0).abs() < 1e-3);
        assert_eq!(b.time_remaining_min, Some(120)); // 40 Wh / 20 W = 2 h
        assert_eq!(b.cycle_count, Some(120));
        assert!(!b.ac_online);
        assert_eq!(b.charge_type, None);
    }

    #[test]
    fn tempo_ate_cheio_e_charge_types() {
        let f = Fake::new();
        bateria_base(&f);
        f.file("/sys/class/power_supply/BAT0/status", "Charging\n")
            .file(
                "/sys/class/power_supply/BAT0/charge_types",
                "Fast Standard [Long_Life]\n",
            )
            .file("/sys/class/power_supply/ADP1/online", "1\n");
        let b = read(&f.root).unwrap().unwrap();
        assert_eq!(b.status, ChargeStatus::Charging);
        assert_eq!(b.time_remaining_min, Some(30)); // (50 - 40) Wh / 20 W = 30 min
        assert_eq!(b.charge_type.as_deref(), Some("Long_Life"));
        assert!(b.ac_online);
    }

    #[test]
    fn fallback_conservacao_via_ideapad() {
        let f = Fake::new();
        bateria_base(&f);
        f.file(
            "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/conservation_mode",
            "1\n",
        );
        // Sem charge_types: usa conservation_mode do ideapad.
        let b = read(&f.root).unwrap().unwrap();
        assert_eq!(b.conservation_mode, Some(true));
        assert_eq!(b.charge_type, None);
    }
}
