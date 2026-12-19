//! Atributos de firmware (`/sys/class/firmware-attributes/*/attributes/*`).
//!
//! O kernel 7.3 não expõe Flip to Boot em `ideapad-laptop` nem em `lenovo-wmi-other`
//! (nenhum dos dois menciona o recurso). Em ThinkPads, o `think-lmi` cria atributos
//! com os nomes que o próprio BIOS informa. Por isso a detecção olha o nome do atributo.

/// `true` se o nome do atributo corresponde a "Flip to Boot" (ignora caixa e separadores).
pub fn is_flip_to_boot(name: &str) -> bool {
    let normal: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    normal.contains("fliptoboot")
}

/// Lista de `possible_values` (separados por `;`).
pub fn parse_possible(text: &str) -> Vec<String> {
    text.trim()
        .split(';')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Escolhe, entre os valores possíveis, o texto que representa ligado ou desligado.
/// `None` se o atributo não tiver um par reconhecível: nesse caso nada é escrito.
pub fn flip_value(possible: &[String], enabled: bool) -> Option<String> {
    let palavras: &[&str] = if enabled {
        &["enable", "on", "true"]
    } else {
        &["disable", "off", "false"]
    };
    possible
        .iter()
        .find(|v| {
            let baixo = v.to_ascii_lowercase();
            palavras.iter().any(|p| baixo == *p || baixo.contains(p))
        })
        .cloned()
}

/// Interpreta o `current_value` de um atributo de flip: `Some(true)` ligado, `Some(false)`
/// desligado, `None` se não der para dizer.
pub fn flip_state(current: &str, possible: &[String]) -> Option<bool> {
    let valor = current.trim();
    let ligado = flip_value(possible, true)?;
    let desligado = flip_value(possible, false)?;
    if valor.eq_ignore_ascii_case(&ligado) {
        Some(true)
    } else if valor.eq_ignore_ascii_case(&desligado) {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconhece_o_nome() {
        assert!(is_flip_to_boot("FlipToBoot"));
        assert!(is_flip_to_boot("flip_to_boot"));
        assert!(is_flip_to_boot("Flip To Boot"));
        assert!(!is_flip_to_boot("BootOrder"));
    }

    #[test]
    fn valores_possiveis_e_estado() {
        let possiveis = parse_possible("Enable;Disable\n");
        assert_eq!(possiveis, vec!["Enable", "Disable"]);
        assert_eq!(flip_value(&possiveis, true).as_deref(), Some("Enable"));
        assert_eq!(flip_value(&possiveis, false).as_deref(), Some("Disable"));
        assert_eq!(flip_state("enable", &possiveis), Some(true));
        assert_eq!(flip_state("Disable", &possiveis), Some(false));
        assert_eq!(flip_state("Other", &possiveis), None);
        assert_eq!(flip_value(&parse_possible("Yes;No"), true), None);
    }
}
