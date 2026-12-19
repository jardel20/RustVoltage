//! Perfis do usuário: combinam vários ajustes aplicados de uma vez.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: String,
    pub name: String,
    /// Nome de ícone Phosphor (ex.: "airplane", "briefcase").
    pub icon: String,
    pub power_profile: Option<crate::power::PowerProfile>,
    pub display_brightness_pct: Option<u8>,
    pub kbd_backlight: Option<u32>,
    /// Ajustes privilegiados (chave do helper → valor), ex.: fn_lock=1, cpu_epp=power.
    pub settings: Vec<(rv_dbus::SettingKey, String)>,
}

/// Três perfis de exemplo: Trabalho, Silencioso e Viagem.
pub fn default_profiles() -> Vec<UserProfile> {
    use crate::power::PowerProfile;
    use rv_dbus::SettingKey;
    vec![
        UserProfile {
            id: "trabalho".into(),
            name: "Trabalho".into(),
            icon: "briefcase".into(),
            power_profile: Some(PowerProfile::Balanced),
            display_brightness_pct: Some(70),
            kbd_backlight: Some(0),
            settings: vec![(SettingKey::ChargeType, "Long_Life".into())],
        },
        UserProfile {
            id: "silencioso".into(),
            name: "Silencioso".into(),
            icon: "moon".into(),
            power_profile: Some(PowerProfile::PowerSaver),
            display_brightness_pct: Some(40),
            kbd_backlight: None,
            settings: vec![(SettingKey::CpuEpp, "balance_power".into())],
        },
        UserProfile {
            id: "viagem".into(),
            name: "Viagem".into(),
            icon: "airplane".into(),
            power_profile: Some(PowerProfile::PowerSaver),
            display_brightness_pct: Some(50),
            kbd_backlight: Some(0),
            settings: vec![(SettingKey::ChargeType, "Standard".into())],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tres_perfis_com_icones() {
        let p = default_profiles();
        assert_eq!(p.len(), 3);
        let icones: Vec<&str> = p.iter().map(|x| x.icon.as_str()).collect();
        assert_eq!(icones, ["briefcase", "moon", "airplane"]);
    }
}
