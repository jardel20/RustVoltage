//! Regras automáticas: "quando <condição> então <ações>".
//!
//! O [`RuleEngine`] dispara as ações na BORDA (transição de falso para verdadeiro), não a
//! cada ciclo. Regras desabilitadas continuam sendo acompanhadas (para que, ao habilitar
//! uma regra cujas condições já valem, ela não dispare de imediato), mas não geram ações.
//! Regra sem condições nunca dispara.
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::power::PowerProfile;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Condition {
    OnAc,
    OnBattery,
    /// Bateria estritamente abaixo de `percent`.
    BatteryBelow {
        percent: u8,
    },
    /// Bateria estritamente acima de `percent`.
    BatteryAbove {
        percent: u8,
    },
    /// Conectado a esse SSID.
    WifiSsid {
        ssid: String,
    },
    /// Não conectado a esse SSID (inclui estar sem Wi-Fi).
    WifiNotSsid {
        ssid: String,
    },
    /// Temperatura do pacote da CPU estritamente acima de `celsius`.
    CpuTempAbove {
        celsius: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    SetPowerProfile {
        profile: PowerProfile,
    },
    SetSetting {
        key: rv_dbus::SettingKey,
        value: String,
    },
    ApplyProfile {
        id: String,
    },
    Notify {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Todas as condições precisam valer (E lógico).
    pub when: Vec<Condition>,
    pub then: Vec<Action>,
}

/// Estado observado no momento da avaliação.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuleContext {
    pub ac_online: bool,
    pub battery_percent: Option<f32>,
    pub ssid: Option<String>,
    pub cpu_temp: Option<f32>,
}

/// Verdadeiro se a condição vale no contexto. Dado ausente (ex.: sem bateria) → falso,
/// exceto `WifiNotSsid`, que vale quando não há SSID igual ao pedido.
pub fn condition_holds(c: &Condition, ctx: &RuleContext) -> bool {
    match c {
        Condition::OnAc => ctx.ac_online,
        Condition::OnBattery => !ctx.ac_online,
        Condition::BatteryBelow { percent } => {
            ctx.battery_percent.is_some_and(|p| p < f32::from(*percent))
        }
        Condition::BatteryAbove { percent } => {
            ctx.battery_percent.is_some_and(|p| p > f32::from(*percent))
        }
        Condition::WifiSsid { ssid } => ctx.ssid.as_deref() == Some(ssid.as_str()),
        Condition::WifiNotSsid { ssid } => ctx.ssid.as_deref() != Some(ssid.as_str()),
        Condition::CpuTempAbove { celsius } => ctx.cpu_temp.is_some_and(|t| t > *celsius),
    }
}

fn rule_holds(rule: &Rule, ctx: &RuleContext) -> bool {
    !rule.when.is_empty() && rule.when.iter().all(|c| condition_holds(c, ctx))
}

#[derive(Debug, Clone, Default)]
pub struct RuleEngine {
    rules: Vec<Rule>,
    /// Último resultado conhecido de cada regra (chave: id).
    valendo: HashMap<String, bool>,
}

impl RuleEngine {
    pub fn new(rules: Vec<Rule>) -> Self {
        Self {
            rules,
            valendo: HashMap::new(),
        }
    }

    /// Troca o conjunto de regras e preserva o estado das que têm o mesmo `id`.
    pub fn set_rules(&mut self, rules: Vec<Rule>) {
        self.valendo
            .retain(|id, _| rules.iter().any(|r| &r.id == id));
        self.rules = rules;
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Avalia todas as regras e devolve `(id, ações)` das que acabaram de passar a valer.
    pub fn evaluate(&mut self, ctx: &RuleContext) -> Vec<(String, Vec<Action>)> {
        let mut disparos = Vec::new();
        for rule in &self.rules {
            let agora = rule_holds(rule, ctx);
            let antes = self.valendo.insert(rule.id.clone(), agora).unwrap_or(false);
            if rule.enabled && agora && !antes {
                disparos.push((rule.id.clone(), rule.then.clone()));
            }
        }
        disparos
    }
}

/// Exemplos desabilitados para o usuário ligar nas configurações.
pub fn default_rules() -> Vec<Rule> {
    vec![
        Rule {
            id: "exemplo-tomada-desempenho".into(),
            name: "Na tomada: desempenho".into(),
            enabled: false,
            when: vec![Condition::OnAc],
            then: vec![Action::SetPowerProfile {
                profile: PowerProfile::Performance,
            }],
        },
        Rule {
            id: "exemplo-bateria-economia".into(),
            name: "Na bateria: economia".into(),
            enabled: false,
            when: vec![Condition::OnBattery],
            then: vec![Action::SetPowerProfile {
                profile: PowerProfile::PowerSaver,
            }],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(ac: bool) -> RuleContext {
        RuleContext {
            ac_online: ac,
            ..Default::default()
        }
    }

    fn regra(id: &str, enabled: bool, when: Vec<Condition>) -> Rule {
        Rule {
            id: id.into(),
            name: id.into(),
            enabled,
            when,
            then: vec![Action::Notify { message: id.into() }],
        }
    }

    #[test]
    fn dispara_so_na_borda_e_reentra() {
        let mut m = RuleEngine::new(vec![regra("ac", true, vec![Condition::OnAc])]);
        assert!(m.evaluate(&ctx(false)).is_empty());
        assert_eq!(m.evaluate(&ctx(true)).len(), 1); // falso → verdadeiro
        assert!(m.evaluate(&ctx(true)).is_empty()); // continua valendo: não repete
        assert!(m.evaluate(&ctx(false)).is_empty()); // saiu
        assert_eq!(m.evaluate(&ctx(true)).len(), 1); // reentrou: dispara de novo
    }

    #[test]
    fn desabilitada_nao_dispara_mas_acompanha() {
        let mut m = RuleEngine::new(vec![regra("x", false, vec![Condition::OnAc])]);
        assert!(m.evaluate(&ctx(true)).is_empty());
        m.set_rules(vec![regra("x", true, vec![Condition::OnAc])]);
        // Já estava valendo ao habilitar: não dispara (não houve borda).
        assert!(m.evaluate(&ctx(true)).is_empty());
        m.evaluate(&ctx(false));
        assert_eq!(m.evaluate(&ctx(true)).len(), 1);
    }

    #[test]
    fn condicoes_combinadas_e_ssid() {
        let when = vec![
            Condition::BatteryBelow { percent: 20 },
            Condition::WifiNotSsid {
                ssid: "Casa".into(),
            },
        ];
        let mut m = RuleEngine::new(vec![regra("r", true, when)]);
        let mut c = RuleContext {
            battery_percent: Some(10.0),
            ssid: Some("Casa".into()),
            ..Default::default()
        };
        assert!(m.evaluate(&c).is_empty());
        c.ssid = Some("Viagem".into());
        assert_eq!(m.evaluate(&c).len(), 1);
        c.battery_percent = None;
        assert!(m.evaluate(&c).is_empty());
    }

    #[test]
    fn sem_condicoes_nunca_dispara() {
        let mut m = RuleEngine::new(vec![regra("vazia", true, vec![])]);
        assert!(m.evaluate(&ctx(true)).is_empty());
    }

    #[test]
    fn temperatura_e_limites() {
        let c = RuleContext {
            cpu_temp: Some(80.0),
            battery_percent: Some(50.0),
            ..Default::default()
        };
        assert!(condition_holds(
            &Condition::CpuTempAbove { celsius: 79.0 },
            &c
        ));
        assert!(!condition_holds(
            &Condition::CpuTempAbove { celsius: 80.0 },
            &c
        ));
        assert!(!condition_holds(
            &Condition::BatteryAbove { percent: 50 },
            &c
        ));
        assert!(condition_holds(
            &Condition::BatteryAbove { percent: 49 },
            &c
        ));
    }

    #[test]
    fn exemplos_vem_desabilitados() {
        let r = default_rules();
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(|x| !x.enabled));
    }
}
