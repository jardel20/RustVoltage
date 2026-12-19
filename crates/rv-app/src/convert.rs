//! Conversões puras (sem Slint, sem D-Bus): regras e perfis entre a UI e o `rv-core`,
//! séries do histórico em SVG, debounce de temperatura, minutos do modo viagem e idioma.
//! Tudo aqui é testável sem janela.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use rv_core::power::PowerProfile;
use rv_core::profiles::UserProfile;
use rv_core::rules::{Action, Condition, Rule};
use rv_core::thermal::Sensor;
use rv_dbus::SettingKey;

/// Condição tal como a UI envia (`kind` é o nome kebab-case do enum `RuleCondition`).
#[derive(Debug, Clone, PartialEq)]
pub struct CondUi {
    pub kind: String,
    pub number: f32,
    pub text: String,
}

/// Ação tal como a UI envia (`kind` é o nome kebab-case do enum `RuleAction`).
#[derive(Debug, Clone, PartialEq)]
pub struct AcaoUi {
    pub kind: String,
    pub text: String,
    pub value: String,
}

/// Regra em formato simples (sem tipos Slint), para cruzar threads.
#[derive(Debug, Clone, PartialEq)]
pub struct RegraUi {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub cond_a: CondUi,
    pub cond_b: CondUi,
    pub acao: AcaoUi,
}

/// Perfil do usuário em formato simples. Valores -1 (ou "") significam "não alterar".
#[derive(Debug, Clone, PartialEq)]
pub struct PerfilUi {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub power: PowerProfile,
    pub brilho: i32,
    pub backlight: i32,
    pub fn_lock: i32,
    pub epp: String,
    pub active: bool,
}

const SEM_CONDICAO: &str = "none";

fn condicao_de_ui(c: &CondUi) -> Result<Option<Condition>, String> {
    let texto = c.text.trim();
    let percentual = c.number.round().clamp(0.0, 100.0) as u8;
    Ok(Some(match c.kind.as_str() {
        SEM_CONDICAO => return Ok(None),
        "on-ac" => Condition::OnAc,
        "on-battery" => Condition::OnBattery,
        "battery-below" => Condition::BatteryBelow {
            percent: percentual,
        },
        "battery-above" => Condition::BatteryAbove {
            percent: percentual,
        },
        "cpu-above" => Condition::CpuTempAbove { celsius: c.number },
        "wifi-same" | "wifi-different" if texto.is_empty() => {
            return Err("Informe o nome da rede Wi-Fi da condição.".into());
        }
        "wifi-same" => Condition::WifiSsid {
            ssid: texto.to_owned(),
        },
        "wifi-different" => Condition::WifiNotSsid {
            ssid: texto.to_owned(),
        },
        outro => return Err(format!("condição desconhecida: {outro}")),
    }))
}

fn condicao_para_ui(c: Option<&Condition>) -> CondUi {
    let vazio = |kind: &str| CondUi {
        kind: kind.to_owned(),
        number: 0.0,
        text: String::new(),
    };
    match c {
        None => vazio(SEM_CONDICAO),
        Some(Condition::OnAc) => vazio("on-ac"),
        Some(Condition::OnBattery) => vazio("on-battery"),
        Some(Condition::BatteryBelow { percent }) => CondUi {
            kind: "battery-below".into(),
            number: f32::from(*percent),
            text: String::new(),
        },
        Some(Condition::BatteryAbove { percent }) => CondUi {
            kind: "battery-above".into(),
            number: f32::from(*percent),
            text: String::new(),
        },
        Some(Condition::CpuTempAbove { celsius }) => CondUi {
            kind: "cpu-above".into(),
            number: *celsius,
            text: String::new(),
        },
        Some(Condition::WifiSsid { ssid }) => CondUi {
            kind: "wifi-same".into(),
            number: 0.0,
            text: ssid.clone(),
        },
        Some(Condition::WifiNotSsid { ssid }) => CondUi {
            kind: "wifi-different".into(),
            number: 0.0,
            text: ssid.clone(),
        },
    }
}

/// Ação da UI. `nome_regra` entra na mensagem padrão de "notificar".
fn acao_de_ui(a: &AcaoUi, nome_regra: &str) -> Result<Action, String> {
    let texto = a.text.trim();
    match a.kind.as_str() {
        "set-profile" => {
            let profile = match a.value.as_str() {
                "economy" => PowerProfile::PowerSaver,
                "balanced" => PowerProfile::Balanced,
                "performance" => PowerProfile::Performance,
                outro => return Err(format!("perfil de energia desconhecido: {outro}")),
            };
            Ok(Action::SetPowerProfile { profile })
        }
        "apply-profile" if texto.is_empty() => {
            Err("Escolha um perfil do usuário para aplicar.".into())
        }
        "apply-profile" => Ok(Action::ApplyProfile {
            id: texto.to_owned(),
        }),
        "set-setting" => {
            let (key, valor) = match texto {
                "epp" => (SettingKey::CpuEpp, a.value.trim().to_owned()),
                // A UI fala em "turbo ligado"; o helper grava `no_turbo` (valor invertido).
                "turbo" => {
                    let ligado = match a.value.trim() {
                        "on" | "1" | "true" => true,
                        "off" | "0" | "false" => false,
                        outro => return Err(format!("valor de turbo inválido: {outro}")),
                    };
                    (
                        SettingKey::CpuNoTurbo,
                        if ligado { "0" } else { "1" }.to_owned(),
                    )
                }
                "fn-lock" => (SettingKey::FnLock, a.value.trim().to_owned()),
                "brightness" => {
                    return Err("Brilho da tela ainda não pode ser usado em regras.".into());
                }
                outro => return Err(format!("ajuste desconhecido em regra: {outro}")),
            };
            let value = key.validate(&valor).map_err(|e| e.to_string())?;
            Ok(Action::SetSetting { key, value })
        }
        "notify" => Ok(Action::Notify {
            message: if texto.is_empty() {
                format!("Regra \"{nome_regra}\" disparada")
            } else {
                texto.to_owned()
            },
        }),
        outro => Err(format!("ação desconhecida: {outro}")),
    }
}

fn acao_para_ui(a: Option<&Action>) -> AcaoUi {
    let vazia = |kind: &str| AcaoUi {
        kind: kind.to_owned(),
        text: String::new(),
        value: String::new(),
    };
    match a {
        None => vazia("none"),
        Some(Action::SetPowerProfile { profile }) => AcaoUi {
            kind: "set-profile".into(),
            text: String::new(),
            value: match profile {
                PowerProfile::PowerSaver => "economy",
                PowerProfile::Balanced => "balanced",
                PowerProfile::Performance => "performance",
            }
            .into(),
        },
        Some(Action::ApplyProfile { id }) => AcaoUi {
            kind: "apply-profile".into(),
            text: id.clone(),
            value: String::new(),
        },
        Some(Action::Notify { message }) => AcaoUi {
            kind: "notify".into(),
            text: message.clone(),
            value: String::new(),
        },
        Some(Action::SetSetting { key, value }) => match key {
            SettingKey::CpuEpp => AcaoUi {
                kind: "set-setting".into(),
                text: "epp".into(),
                value: value.clone(),
            },
            SettingKey::CpuNoTurbo => AcaoUi {
                kind: "set-setting".into(),
                text: "turbo".into(),
                value: if value == "0" { "on" } else { "off" }.into(),
            },
            SettingKey::FnLock => AcaoUi {
                kind: "set-setting".into(),
                text: "fn-lock".into(),
                value: if value == "1" { "on" } else { "off" }.into(),
            },
            // Ajuste que a UI ainda não representa: aparece como "nenhuma".
            _ => vazia("none"),
        },
    }
}

/// Converte a regra da UI em regra do core. Com `existente`, preserva o que a UI não
/// representa (condições além de duas e ações além da primeira).
pub fn regra_de_ui(ui: &RegraUi, existente: Option<&Rule>) -> Result<Rule, String> {
    if ui.name.trim().is_empty() {
        return Err("Dê um nome à regra.".into());
    }
    let mut quando = Vec::new();
    for c in [&ui.cond_a, &ui.cond_b] {
        if let Some(cond) = condicao_de_ui(c)? {
            quando.push(cond);
        }
    }
    if quando.is_empty() {
        return Err("Escolha pelo menos uma condição.".into());
    }
    let primeira = acao_de_ui(&ui.acao, ui.name.trim())?;
    let mut entao = vec![primeira];
    if let Some(antiga) = existente {
        // Condições além das duas da UI continuam valendo.
        quando.extend(antiga.when.iter().skip(2).cloned());
        entao.extend(antiga.then.iter().skip(1).cloned());
    }
    Ok(Rule {
        id: ui.id.clone(),
        name: ui.name.trim().to_owned(),
        enabled: ui.enabled,
        when: quando,
        then: entao,
    })
}

/// Regra do core em formato da UI.
pub fn regra_para_ui(r: &Rule) -> RegraUi {
    RegraUi {
        id: r.id.clone(),
        name: r.name.clone(),
        enabled: r.enabled,
        cond_a: condicao_para_ui(r.when.first()),
        cond_b: condicao_para_ui(r.when.get(1)),
        acao: acao_para_ui(r.then.first()),
    }
}

/// Ícone do perfil: a UI só conhece seis nomes. Ícones do core fora desse conjunto viram
/// o equivalente mais próximo (ou "user-circle").
pub fn icone_para_ui(icone: &str) -> &'static str {
    match icone {
        "airplane" => "airplane",
        "lightning" => "lightning",
        "leaf" | "moon" => "leaf",
        "rocket" => "rocket",
        "house" | "briefcase" => "house",
        _ => "user-circle",
    }
}

/// Converte o perfil da UI. `existente` preserva ajustes que a UI não mostra (ex.: modo de carga).
pub fn perfil_de_ui(ui: &PerfilUi, existente: Option<&UserProfile>) -> Result<UserProfile, String> {
    if ui.name.trim().is_empty() {
        return Err("Dê um nome ao perfil.".into());
    }
    let mut ajustes: Vec<(SettingKey, String)> = existente
        .map(|p| {
            p.settings
                .iter()
                .filter(|(k, _)| !matches!(k, SettingKey::FnLock | SettingKey::CpuEpp))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if ui.fn_lock >= 0 {
        let valor = if ui.fn_lock == 1 { "1" } else { "0" };
        ajustes.push((SettingKey::FnLock, valor.to_owned()));
    }
    let epp = ui.epp.trim();
    if !epp.is_empty() {
        let valor = SettingKey::CpuEpp
            .validate(epp)
            .map_err(|e| e.to_string())?;
        ajustes.push((SettingKey::CpuEpp, valor));
    }
    Ok(UserProfile {
        id: ui.id.clone(),
        name: ui.name.trim().to_owned(),
        icon: ui.icon.clone(),
        power_profile: Some(ui.power),
        display_brightness_pct: if ui.brilho < 0 {
            None
        } else {
            Some(ui.brilho.min(100) as u8)
        },
        kbd_backlight: if ui.backlight < 0 {
            None
        } else {
            Some(ui.backlight as u32)
        },
        settings: ajustes,
    })
}

/// Perfil do core em formato da UI.
pub fn perfil_para_ui(p: &UserProfile, ativo: bool) -> PerfilUi {
    let ajuste = |chave: SettingKey| {
        p.settings
            .iter()
            .find(|(k, _)| *k == chave)
            .map(|(_, v)| v.clone())
    };
    PerfilUi {
        id: p.id.clone(),
        name: p.name.clone(),
        icon: icone_para_ui(&p.icon).to_owned(),
        power: p.power_profile.unwrap_or(PowerProfile::Balanced),
        brilho: p.display_brightness_pct.map_or(-1, i32::from),
        backlight: p.kbd_backlight.map_or(-1, |v| v as i32),
        fn_lock: match ajuste(SettingKey::FnLock).as_deref() {
            Some("1") => 1,
            Some(_) => 0,
            None => -1,
        },
        epp: ajuste(SettingKey::CpuEpp).unwrap_or_default(),
        active: ativo,
    }
}

/// Ponto de série de tempo: (timestamp UNIX, valor).
pub type Ponto = (i64, f64);

/// Série pronta para a UI: caminhos SVG num viewbox 1000 × 1000 e rótulos.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SerieTexto {
    pub tem_dados: bool,
    pub linha: String,
    pub area: String,
    pub topo: String,
    pub meio: String,
    pub base: String,
    pub inicio: String,
    pub fim: String,
    pub ultimo: String,
}

/// Monta a série: `x` distribuído de 0 a 1000 pela ordem das amostras e
/// `y = 1000 - (valor - mín) / (máx - mín) * 1000`, limitado ao intervalo.
pub fn serie(
    pontos: &[Ponto],
    vmin: f64,
    vmax: f64,
    sufixo: &str,
    rotulo_x: impl Fn(i64) -> String,
) -> SerieTexto {
    if pontos.is_empty() {
        return SerieTexto::default();
    }
    // Um único ponto vira um segmento horizontal, para a linha aparecer.
    let duplicado = [pontos[0], pontos[0]];
    let pts: &[Ponto] = if pontos.len() == 1 {
        &duplicado
    } else {
        pontos
    };
    let n = pts.len();
    let amplitude = (vmax - vmin).max(f64::EPSILON);
    let mut linha = String::new();
    for (i, (_, v)) in pts.iter().enumerate() {
        let x = i as f64 / (n - 1) as f64 * 1000.0;
        let t = ((v - vmin) / amplitude).clamp(0.0, 1.0);
        let y = 1000.0 - t * 1000.0;
        let cmd = if i == 0 { "M" } else { "L" };
        linha.push_str(&format!("{cmd} {x:.1} {y:.1} "));
    }
    let linha = linha.trim_end().to_owned();
    let area = format!("{linha} L 1000 1000 L 0 1000 Z");
    let ultimo = pontos[pontos.len() - 1].1;
    SerieTexto {
        tem_dados: true,
        linha,
        area,
        topo: format!("{vmax:.0}{sufixo}"),
        meio: format!("{:.0}{sufixo}", (vmax + vmin) / 2.0),
        base: format!("{vmin:.0}{sufixo}"),
        inicio: rotulo_x(pontos[0].0),
        fim: rotulo_x(pontos[pontos.len() - 1].0),
        ultimo: format!("{ultimo:.0}{sufixo}"),
    }
}

/// Filtra sensores de temperatura para o alerta: só sobrevive ao filtro o que ficou
/// acima de `limite` por pelo menos `sustento`. Antes disso o valor é levado para logo
/// abaixo do limite, dentro da histerese do `AlertTracker` (ele não dispara nem rearma).
pub fn temperaturas_sustentadas(
    sensores: &[Sensor],
    limite: f32,
    quente_desde: &mut HashMap<String, Instant>,
    agora: Instant,
    sustento: Duration,
) -> Vec<Sensor> {
    sensores
        .iter()
        .map(|s| {
            if s.celsius < limite {
                quente_desde.remove(&s.label);
                return s.clone();
            }
            let inicio = *quente_desde.entry(s.label.clone()).or_insert(agora);
            if agora.duration_since(inicio) >= sustento {
                s.clone()
            } else {
                let mut ajustado = s.clone();
                ajustado.celsius = limite - 0.1;
                ajustado
            }
        })
        .collect()
}

/// Minutos restantes do modo viagem. `-1` = "até encher" ou desconhecido.
pub fn minutos_viagem(ate: u64, agora: u64) -> i32 {
    if ate == u64::MAX {
        return -1;
    }
    let segundos = ate.saturating_sub(agora);
    (segundos.div_ceil(60)).min(i32::MAX as u64) as i32
}

/// Idioma efetivo da interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Idioma {
    #[default]
    PtBr,
    En,
}

impl Idioma {
    /// Código do catálogo embutido (`select_bundled_translation`); vazio = inglês-fonte.
    pub fn codigo_slint(self) -> &'static str {
        match self {
            Idioma::PtBr => "pt_BR",
            Idioma::En => "",
        }
    }

    /// Escolhe o texto conforme o idioma.
    pub fn t<'a>(self, pt: &'a str, en: &'a str) -> &'a str {
        match self {
            Idioma::PtBr => pt,
            Idioma::En => en,
        }
    }
}

/// Resolve o idioma: `config` ("pt_BR" | "en" | ""), depois `LANG` quando está em "sistema".
pub fn idioma_efetivo(config: &str, lang_ambiente: &str) -> Idioma {
    match config {
        "pt_BR" | "pt-BR" => Idioma::PtBr,
        "en" => Idioma::En,
        _ if lang_ambiente.starts_with("pt") => Idioma::PtBr,
        _ => Idioma::En,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(kind: &str, number: f32, text: &str) -> CondUi {
        CondUi {
            kind: kind.into(),
            number,
            text: text.into(),
        }
    }

    fn acao(kind: &str, text: &str, value: &str) -> AcaoUi {
        AcaoUi {
            kind: kind.into(),
            text: text.into(),
            value: value.into(),
        }
    }

    fn regra_ui(acao: AcaoUi) -> RegraUi {
        RegraUi {
            id: String::new(),
            name: "Teste".into(),
            enabled: true,
            cond_a: cond("on-ac", 0.0, ""),
            cond_b: cond("none", 0.0, ""),
            acao,
        }
    }

    #[test]
    fn regra_de_perfil_de_energia() {
        let r = regra_de_ui(&regra_ui(acao("set-profile", "", "economy")), None).unwrap();
        assert_eq!(r.when, vec![Condition::OnAc]);
        assert_eq!(
            r.then,
            vec![Action::SetPowerProfile {
                profile: PowerProfile::PowerSaver
            }]
        );
    }

    #[test]
    fn turbo_e_invertido_para_no_turbo() {
        let ligado = regra_de_ui(&regra_ui(acao("set-setting", "turbo", "on")), None).unwrap();
        assert_eq!(
            ligado.then,
            vec![Action::SetSetting {
                key: SettingKey::CpuNoTurbo,
                value: "0".into()
            }]
        );
        let desligado = regra_de_ui(&regra_ui(acao("set-setting", "turbo", "off")), None).unwrap();
        assert_eq!(
            desligado.then,
            vec![Action::SetSetting {
                key: SettingKey::CpuNoTurbo,
                value: "1".into()
            }]
        );
    }

    #[test]
    fn valor_de_epp_invalido_e_recusado() {
        let erro = regra_de_ui(&regra_ui(acao("set-setting", "epp", "nao-existe")), None);
        assert!(erro.is_err());
    }

    #[test]
    fn brilho_em_regra_nao_e_suportado() {
        let erro = regra_de_ui(&regra_ui(acao("set-setting", "brightness", "50")), None);
        assert!(erro.unwrap_err().contains("Brilho"));
    }

    #[test]
    fn condicao_wifi_exige_nome() {
        let mut r = regra_ui(acao("notify", "", ""));
        r.cond_a = cond("wifi-same", 0.0, "  ");
        assert!(regra_de_ui(&r, None).is_err());
        r.cond_a = cond("wifi-different", 0.0, "Casa");
        let ok = regra_de_ui(&r, None).unwrap();
        assert_eq!(
            ok.when,
            vec![Condition::WifiNotSsid {
                ssid: "Casa".into()
            }]
        );
    }

    #[test]
    fn preserva_condicoes_e_acoes_extras_ao_editar() {
        let antiga = Rule {
            id: "x".into(),
            name: "Antiga".into(),
            enabled: true,
            when: vec![
                Condition::OnAc,
                Condition::BatteryAbove { percent: 10 },
                Condition::CpuTempAbove { celsius: 70.0 },
            ],
            then: vec![
                Action::Notify {
                    message: "a".into(),
                },
                Action::Notify {
                    message: "b".into(),
                },
            ],
        };
        let mut r = regra_ui(acao("notify", "novo", ""));
        r.id = "x".into();
        let nova = regra_de_ui(&r, Some(&antiga)).unwrap();
        // A UI mostrou só a primeira condição (a segunda foi apagada), então a terceira
        // (que a UI não representa) continua valendo.
        assert_eq!(
            nova.when,
            vec![Condition::OnAc, Condition::CpuTempAbove { celsius: 70.0 }]
        );
        assert_eq!(nova.then.len(), 2);
        assert_eq!(
            nova.then[0],
            Action::Notify {
                message: "novo".into()
            }
        );
    }

    #[test]
    fn ida_e_volta_de_regra() {
        let original = Rule {
            id: "r".into(),
            name: "Ida e volta".into(),
            enabled: false,
            when: vec![Condition::BatteryBelow { percent: 20 }],
            then: vec![Action::SetSetting {
                key: SettingKey::FnLock,
                value: "1".into(),
            }],
        };
        let ui = regra_para_ui(&original);
        assert_eq!(ui.acao.text, "fn-lock");
        assert_eq!(ui.acao.value, "on");
        let volta = regra_de_ui(&ui, Some(&original)).unwrap();
        assert_eq!(volta, original);
    }

    #[test]
    fn perfil_mapeia_icones_desconhecidos() {
        assert_eq!(icone_para_ui("briefcase"), "house");
        assert_eq!(icone_para_ui("moon"), "leaf");
        assert_eq!(icone_para_ui("qualquer"), "user-circle");
    }

    #[test]
    fn perfil_preserva_modo_de_carga() {
        let existente = UserProfile {
            id: "p".into(),
            name: "P".into(),
            icon: "house".into(),
            power_profile: Some(PowerProfile::Balanced),
            display_brightness_pct: None,
            kbd_backlight: None,
            settings: vec![
                (SettingKey::ChargeType, "Standard".into()),
                (SettingKey::FnLock, "0".into()),
            ],
        };
        let ui = PerfilUi {
            id: "p".into(),
            name: "P".into(),
            icon: "house".into(),
            power: PowerProfile::Performance,
            brilho: 50,
            backlight: -1,
            fn_lock: 1,
            epp: "power".into(),
            active: false,
        };
        let novo = perfil_de_ui(&ui, Some(&existente)).unwrap();
        assert!(
            novo.settings
                .contains(&(SettingKey::ChargeType, "Standard".into()))
        );
        assert!(novo.settings.contains(&(SettingKey::FnLock, "1".into())));
        assert!(
            novo.settings
                .contains(&(SettingKey::CpuEpp, "power".into()))
        );
        assert_eq!(novo.display_brightness_pct, Some(50));
        assert_eq!(novo.kbd_backlight, None);
    }

    #[test]
    fn serie_normaliza_e_rotula() {
        let pontos = vec![(0_i64, 0.0), (10, 50.0), (20, 100.0)];
        let s = serie(&pontos, 0.0, 100.0, " %", |t| format!("t{t}"));
        assert!(s.tem_dados);
        assert_eq!(s.linha, "M 0.0 1000.0 L 500.0 500.0 L 1000.0 0.0");
        assert_eq!(s.topo, "100 %");
        assert_eq!(s.base, "0 %");
        assert_eq!(s.inicio, "t0");
        assert_eq!(s.fim, "t20");
        assert_eq!(s.ultimo, "100 %");
        assert!(s.area.ends_with("L 1000 1000 L 0 1000 Z"));
    }

    #[test]
    fn serie_vazia_nao_tem_dados() {
        assert!(!serie(&[], 0.0, 1.0, "", |_| String::new()).tem_dados);
    }

    #[test]
    fn temperatura_so_passa_apos_sustento() {
        let mut quente = HashMap::new();
        let t0 = Instant::now();
        let sensor = Sensor {
            label: "CPU (pacote)".into(),
            celsius: 95.0,
            critical: None,
        };
        let sustento = Duration::from_secs(30);
        let cedo = temperaturas_sustentadas(
            std::slice::from_ref(&sensor),
            90.0,
            &mut quente,
            t0,
            sustento,
        );
        assert!(cedo[0].celsius < 90.0, "ainda não sustentado");
        let tarde = temperaturas_sustentadas(
            std::slice::from_ref(&sensor),
            90.0,
            &mut quente,
            t0 + Duration::from_secs(31),
            sustento,
        );
        assert_eq!(tarde[0].celsius, 95.0);
    }

    #[test]
    fn temperatura_abaixo_do_limite_zera_contagem() {
        let mut quente = HashMap::new();
        let t0 = Instant::now();
        let quente_s = Sensor {
            label: "c".into(),
            celsius: 95.0,
            critical: None,
        };
        let frio_s = Sensor {
            label: "c".into(),
            celsius: 60.0,
            critical: None,
        };
        let sustento = Duration::from_secs(30);
        temperaturas_sustentadas(
            std::slice::from_ref(&quente_s),
            90.0,
            &mut quente,
            t0,
            sustento,
        );
        temperaturas_sustentadas(
            std::slice::from_ref(&frio_s),
            90.0,
            &mut quente,
            t0,
            sustento,
        );
        assert!(quente.is_empty());
    }

    #[test]
    fn minutos_do_modo_viagem() {
        assert_eq!(minutos_viagem(u64::MAX, 100), -1);
        assert_eq!(minutos_viagem(100 + 61, 100), 2);
        assert_eq!(minutos_viagem(50, 100), 0);
    }

    #[test]
    fn idioma_segue_config_e_ambiente() {
        assert_eq!(idioma_efetivo("pt_BR", "en_US"), Idioma::PtBr);
        assert_eq!(idioma_efetivo("en", "pt_BR"), Idioma::En);
        assert_eq!(idioma_efetivo("", "pt_BR.UTF-8"), Idioma::PtBr);
        assert_eq!(idioma_efetivo("", "C"), Idioma::En);
    }
}
