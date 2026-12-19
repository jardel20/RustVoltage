//! Ventilador: modos com nome e descrição para a interface, e leitura do modo atual.
//!
//! A conclusão sobre o significado dos valores está em [`rv_dbus::fan`] (fonte do kernel
//! 7.3). Em resumo: 0 silencioso, 1 padrão, 2 limpeza de poeira (temporária) e 4
//! dissipação térmica. O `fan_mode` não é controlado pelo `platform_profile`; quando muda
//! junto com o perfil, a alteração vem do firmware.

use serde::{Deserialize, Serialize};

use crate::sysfs::SysfsRoot;

pub use rv_dbus::fan::{FAN_DUST_CLEANING, FAN_DUST_DEFAULT_SECS, FAN_DUST_MAX_SECS, FAN_MODES};

/// Modo do ventilador pronto para exibir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanModeInfo {
    pub value: u8,
    pub name: String,
    pub description: String,
    /// `true` para a limpeza de poeira, que volta ao modo anterior sozinha.
    pub temporary: bool,
}

/// Todos os modos aceitos pelo kernel, com nome e descrição (pt-BR).
pub fn modes() -> Vec<FanModeInfo> {
    rv_dbus::fan::FAN_MODE_NAMES
        .iter()
        .map(|m| FanModeInfo {
            value: m.value,
            name: m.name.to_owned(),
            description: m.description.to_owned(),
            temporary: m.temporary,
        })
        .collect()
}

/// Modo atual lido do sysfs (`ideapad_acpi`), se o atributo existir.
pub fn current(root: &SysfsRoot) -> Option<u8> {
    let dev = root.find_ideapad_device()?;
    root.read_string(dev.join("fan_mode"))
        .and_then(|raw| rv_dbus::fan::parse_mode(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn modos_com_nome() {
        let m = modes();
        assert_eq!(m.len(), 4);
        assert!(m.iter().any(|x| x.value == 2 && x.temporary));
        assert!(m.iter().all(|x| !x.name.is_empty()));
    }

    #[test]
    fn le_o_modo_atual() {
        let f = Fake::new();
        assert_eq!(current(&f.root), None);
        f.file(
            "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/fan_mode",
            "4\n",
        );
        assert_eq!(current(&f.root), Some(4));
    }
}
