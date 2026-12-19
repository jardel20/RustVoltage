//! Modos do ventilador (`fan_mode` do `ideapad_acpi`).
//!
//! Achados no fonte do kernel 7.3 (`drivers/platform/x86/lenovo/ideapad-laptop.c`):
//! - `fan_mode_store` aceita 0, 1, 2 e 4 e rejeita 3 e valores acima de 4 (`-EINVAL`).
//! - `Documentation/ABI/testing/sysfs-platform-ideapad-laptop` documenta: 0 = modo super
//!   silencioso, 1 = modo padrão, 2 = limpeza de poeira, 4 = dissipação térmica eficiente.
//! - O driver não lê nem escreve `fan_mode` em `dytc_profile_set`. A troca de perfil
//!   (`platform_profile`, via DYTC) é independente. Quando o `fan_mode` muda junto com o
//!   perfil nesta máquina, a alteração vem do EC/firmware, que o kernel não documenta.
//!   Por isso o helper não reaplica `fan_mode` ao trocar o perfil nem após o resume.
//! - "Limpeza de poeira" (2) é ação temporária: o ABI não diz a duração, então o helper
//!   só entra nesse modo por `StartFanDustCleaning` (com prazo máximo) e volta ao modo
//!   anterior sozinho. Nunca persiste o 2 como preferência.

/// Valores que o kernel aceita em `fan_mode`.
pub const FAN_MODES: &[u8] = &[0, 1, 2, 4];
/// Modos que podem ser escolhidos como preferência permanente.
pub const FAN_PERSISTENT_MODES: &[u8] = &[0, 1, 4];
/// Modo "limpeza de poeira", que é temporário.
pub const FAN_DUST_CLEANING: u8 = 2;
/// Duração padrão da limpeza de poeira. Escolha do projeto: o kernel não define prazo.
pub const FAN_DUST_DEFAULT_SECS: u32 = 120;
/// Duração máxima aceita para a limpeza de poeira.
pub const FAN_DUST_MAX_SECS: u32 = 600;

/// Descrição de um modo para a interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanModeName {
    pub value: u8,
    pub name: &'static str,
    pub description: &'static str,
    /// `true` para ações que voltam sozinhas ao modo anterior.
    pub temporary: bool,
}

/// Nomes e descrições dos modos (pt-BR). A UI traduz o que estiver em `name`.
pub const FAN_MODE_NAMES: &[FanModeName] = &[
    FanModeName {
        value: 0,
        name: "Silencioso",
        description: "Ventilador mais silencioso, com menos refrigeração.",
        temporary: false,
    },
    FanModeName {
        value: 1,
        name: "Padrão",
        description: "Equilíbrio entre ruído e temperatura.",
        temporary: false,
    },
    FanModeName {
        value: 2,
        name: "Limpar poeira",
        description: "Ventilador em alta rotação por alguns minutos, para expulsar poeira. Depois volta ao modo anterior.",
        temporary: true,
    },
    FanModeName {
        value: 4,
        name: "Dissipação térmica",
        description: "Prioriza a refrigeração, com mais ruído.",
        temporary: false,
    },
];

/// Converte um valor do sysfs (`"0"`..`"4"`) em um valor válido de `fan_mode`.
pub fn parse_mode(raw: &str) -> Option<u8> {
    raw.trim()
        .parse::<u8>()
        .ok()
        .filter(|v| FAN_MODES.contains(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modos_conferem_com_o_kernel() {
        assert_eq!(FAN_MODES, &[0, 1, 2, 4]);
        for m in FAN_PERSISTENT_MODES {
            assert!(FAN_MODES.contains(m));
            assert_ne!(*m, FAN_DUST_CLEANING);
        }
        assert!(parse_mode("3").is_none());
        assert_eq!(parse_mode(" 4\n"), Some(4));
        let temporarios: Vec<u8> = FAN_MODE_NAMES
            .iter()
            .filter(|m| m.temporary)
            .map(|m| m.value)
            .collect();
        assert_eq!(temporarios, vec![FAN_DUST_CLEANING]);
    }
}
