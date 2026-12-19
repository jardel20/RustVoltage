//! Diagnóstico de carregador USB-C (UCSI: `ucsi-source-psy-*`).
use serde::{Deserialize, Serialize};

use crate::sysfs::{SysfsRoot, parse_bracketed};

const POWER_SUPPLY: &str = "/sys/class/power_supply";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsbcPort {
    pub name: String,
    pub online: bool,
    pub voltage_v: f32,
    pub current_max_a: f32,
    /// voltage * current_max (W negociados).
    pub power_w: f32,
    pub usb_type: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChargerVerdict {
    /// Nenhuma porta USB-C está fornecendo energia.
    None,
    /// Carregador conectado, mas abaixo do limiar.
    Weak,
    /// Carregador conectado com potência acima do limiar.
    Ok,
    /// Porta online sem dados de tensão/corrente (comum: o UCSI deste firmware reporta 0 V e 0 A).
    Unknown,
}

/// Portas USB-C com fonte de energia (UCSI). Vazio se o kernel não expuser UCSI.
pub fn read(root: &SysfsRoot) -> Vec<UsbcPort> {
    root.dirs_matching(POWER_SUPPLY, "ucsi-source-psy-", "")
        .into_iter()
        .map(|dir| {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let voltage_v = root.read_f32(dir.join("voltage_now")).unwrap_or(0.0) / 1e6;
            let current_max_a = root.read_f32(dir.join("current_max")).unwrap_or(0.0) / 1e6;
            let usb_type = root
                .read_string(dir.join("usb_type"))
                .map(|t| {
                    let (_, ativo) = parse_bracketed(&t);
                    ativo.unwrap_or(t)
                })
                .unwrap_or_default();
            UsbcPort {
                online: root.read_u64(dir.join("online")) == Some(1),
                power_w: voltage_v * current_max_a,
                voltage_v,
                current_max_a,
                usb_type,
                name,
            }
        })
        .collect()
}

/// Avalia o carregador pela porta online de maior potência informada:
/// `None` sem porta online; `Unknown` se as portas online não informam potência (> 0 W);
/// `Weak` se abaixo de `weak_below_w`; senão `Ok`.
pub fn verdict(ports: &[UsbcPort], weak_below_w: f32) -> ChargerVerdict {
    if !ports.iter().any(|p| p.online) {
        return ChargerVerdict::None;
    }
    let melhor = ports
        .iter()
        .filter(|p| p.online && p.power_w > 0.0)
        .map(|p| p.power_w)
        .reduce(f32::max);
    match melhor {
        None => ChargerVerdict::Unknown,
        Some(w) if w < weak_below_w => ChargerVerdict::Weak,
        Some(_) => ChargerVerdict::Ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn le_porta_e_avalia() {
        let f = Fake::new();
        let p = "/sys/class/power_supply/ucsi-source-psy-USBC000:001";
        f.file(&format!("{p}/online"), "1\n")
            .file(&format!("{p}/voltage_now"), "20000000\n")
            .file(&format!("{p}/current_max"), "3000000\n")
            .file(&format!("{p}/usb_type"), "PD [PD_PPS] Unknown\n");
        let portas = read(&f.root);
        assert_eq!(portas.len(), 1);
        assert!((portas[0].power_w - 60.0).abs() < 1e-3);
        assert_eq!(portas[0].usb_type, "PD_PPS");
        assert_eq!(verdict(&portas, 45.0), ChargerVerdict::Ok);
        assert_eq!(verdict(&portas, 90.0), ChargerVerdict::Weak);
    }

    #[test]
    fn sem_porta_online() {
        let f = Fake::new();
        f.file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:002/online",
            "0\n",
        );
        let portas = read(&f.root);
        assert_eq!(verdict(&portas, 45.0), ChargerVerdict::None);
        assert_eq!(verdict(&[], 45.0), ChargerVerdict::None);
    }

    #[test]
    fn online_sem_dados_e_unknown() {
        let f = Fake::new();
        // Mesmo caso do firmware real: online=1 mas tensão e corrente 0.
        f.file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:001/online",
            "1\n",
        )
        .file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:001/voltage_now",
            "0\n",
        )
        .file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:001/current_max",
            "0\n",
        );
        assert_eq!(verdict(&read(&f.root), 45.0), ChargerVerdict::Unknown);
    }
}
