//! Limite de carga personalizado, emulado pelo helper.
//!
//! O firmware só oferece `charge_types` (Fast, Standard, Long_Life). Long_Life para a
//! carga em cerca de 80%. Com um limite L entre 80 e 99, o helper alterna entre Standard
//! (carrega) e Long_Life (para), com histerese de 3 pontos para não oscilar.

/// Menor limite que este firmware consegue emular.
pub const CHARGE_LIMIT_MIN: u8 = 80;
/// 100 significa "sem limite": a emulação é desligada.
pub const CHARGE_LIMIT_OFF: u8 = 100;
/// Histerese em pontos de bateria.
pub const CHARGE_LIMIT_HYSTERESIS: f32 = 3.0;

/// Valida um limite pedido pelo cliente. Devolve o próprio valor quando aceito.
pub fn check(percent: u8) -> Result<u8, String> {
    if percent > CHARGE_LIMIT_OFF {
        return Err(format!("limite {percent}% fora de 80 a 100"));
    }
    if percent < CHARGE_LIMIT_MIN {
        return Err(format!(
            "este firmware não suporta limite abaixo de {CHARGE_LIMIT_MIN}%: o modo Long_Life já para a carga em cerca de {CHARGE_LIMIT_MIN}%, e não há modo mais restritivo"
        ));
    }
    Ok(percent)
}

/// `true` se o limite precisa de emulação (80 a 99).
pub fn is_active(limit: Option<u8>) -> bool {
    matches!(limit, Some(p) if (CHARGE_LIMIT_MIN..CHARGE_LIMIT_OFF).contains(&p))
}

/// Modo de carga desejado para a capacidade atual (com o carregador conectado).
///
/// - `capacity >= limit`: Long_Life (o firmware para de carregar).
/// - `capacity < limit - 3`: Standard (carrega).
/// - Na faixa de histerese (entre `limit - 3` e `limit`): mantém Long_Life se já estava
///   nele; senão Standard.
pub fn decide(limit: u8, capacity: f32, current: Option<&str>) -> &'static str {
    let limite = f32::from(limit);
    if capacity >= limite {
        "Long_Life"
    } else if capacity < limite - CHARGE_LIMIT_HYSTERESIS {
        "Standard"
    } else if current == Some("Long_Life") {
        "Long_Life"
    } else {
        "Standard"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valida_faixa() {
        assert!(check(79).unwrap_err().contains("não suporta"));
        assert_eq!(check(80), Ok(80));
        assert_eq!(check(100), Ok(100));
        assert!(check(101).is_err());
    }

    #[test]
    fn subida_e_descida_com_histerese() {
        // Limite 90: carrega até 90, para, e só volta a carregar abaixo de 87.
        let mut atual = Some("Standard");
        let mut sequencia = Vec::new();
        for cap in [50.0, 86.0, 88.0, 90.0, 91.0, 89.0, 88.0, 86.9, 88.0] {
            let alvo = decide(90, cap, atual);
            sequencia.push((cap, alvo));
            atual = Some(alvo);
        }
        assert_eq!(
            sequencia,
            vec![
                (50.0, "Standard"),
                (86.0, "Standard"),
                (88.0, "Standard"),
                (90.0, "Long_Life"),
                (91.0, "Long_Life"),
                (89.0, "Long_Life"),
                (88.0, "Long_Life"),
                (86.9, "Standard"),
                (88.0, "Standard"),
            ]
        );
    }

    #[test]
    fn limite_80_e_long_life_fixo_acima_de_80() {
        assert_eq!(decide(80, 80.0, Some("Standard")), "Long_Life");
        assert_eq!(decide(80, 79.0, Some("Long_Life")), "Long_Life");
        assert_eq!(decide(80, 76.0, Some("Long_Life")), "Standard");
    }

    #[test]
    fn ativo_so_entre_80_e_99() {
        assert!(!is_active(None));
        assert!(!is_active(Some(100)));
        assert!(is_active(Some(80)));
        assert!(is_active(Some(99)));
    }
}
