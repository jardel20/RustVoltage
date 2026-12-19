//! Decide QUANDO notificar (o envio em si é da GUI, via notify-rust).
//!
//! Cada alerta tem histerese: dispara uma vez ao cruzar o limite e só volta a disparar
//! depois de "desarmar" (bateria: subir 5 pontos acima do limite; temperatura: cair 5 °C
//! abaixo do limite; carregador e ciclos: a condição deixar de valer).
use std::collections::{HashMap, HashSet};

use rv_dbus::SsdDevice;
use serde::{Deserialize, Serialize};

use crate::battery::{BatteryInfo, ChargeStatus};
use crate::thermal::Sensor;
use crate::usbc::ChargerVerdict;

/// Histerese em pontos de bateria e em graus Celsius.
const HISTERESE_PERCENT: f32 = 5.0;
const HISTERESE_CELSIUS: f32 = 5.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyConfig {
    pub enabled: bool,
    pub battery_low_percent: u8,
    pub battery_full_reminder: bool,
    pub temp_high_celsius: f32,
    pub weak_charger_below_w: f32,
    pub cycles_warn_above: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Alert {
    BatteryLow(u8),
    BatteryFull,
    TempHigh {
        label: String,
        celsius: f32,
    },
    WeakCharger {
        watts: f32,
    },
    HighCycles(u32),
    /// SSD com desgaste igual ou acima de [`SSD_DESGASTE_ALERTA`] (%).
    SsdWear(u8),
    /// Reserva de blocos do SSD abaixo do limite do fabricante (%).
    SsdSpareLow(u8),
    /// Número total de erros de mídia; avisa quando o número sobe.
    SsdMediaErrors(u64),
    /// Aviso crítico do NVMe (bits diferentes de zero).
    SsdCriticalWarning,
}

/// Desgaste (%) a partir do qual o SSD é sinalizado.
pub const SSD_DESGASTE_ALERTA: u32 = 80;
/// Histerese do desgaste: só rearma abaixo deste valor.
const SSD_DESGASTE_REARME: u32 = 75;
/// Pontos acima do limite da reserva para rearmar o alerta.
const SSD_RESERVA_HISTERESE: u32 = 5;

/// Estado de alertas de um dispositivo SSD entre avaliações.
#[derive(Debug, Clone, Default, PartialEq)]
struct SsdFlags {
    desgaste: bool,
    reserva: bool,
    erros_vistos: u64,
    critico: bool,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            battery_low_percent: 15,
            battery_full_reminder: false,
            temp_high_celsius: 90.0,
            weak_charger_below_w: 45.0,
            cycles_warn_above: 800,
        }
    }
}

/// Estado de histerese entre chamadas de [`AlertTracker::evaluate`]. Guarde uma instância
/// viva enquanto o app roda.
#[derive(Debug, Clone, Default)]
pub struct AlertTracker {
    bateria_baixa_disparada: bool,
    cheia_disparada: bool,
    temperaturas_disparadas: HashSet<String>,
    carregador_fraco_disparado: bool,
    ciclos_disparados: bool,
    ssd: HashMap<String, SsdFlags>,
}

impl AlertTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Avalia o estado atual e devolve só os alertas NOVOS desta rodada.
    pub fn evaluate(
        &mut self,
        cfg: &NotifyConfig,
        battery: Option<&BatteryInfo>,
        sensors: &[Sensor],
        verdict: ChargerVerdict,
        charger_w: f32,
    ) -> Vec<Alert> {
        if !cfg.enabled {
            return Vec::new();
        }
        let mut out = Vec::new();

        if let Some(b) = battery {
            self.bateria(cfg, b, &mut out);
        }

        self.temperaturas(cfg, sensors, &mut out);

        // Carregador fraco: dispara na transição para `Weak`, rearma quando deixa de ser.
        if verdict == ChargerVerdict::Weak {
            if !self.carregador_fraco_disparado {
                self.carregador_fraco_disparado = true;
                out.push(Alert::WeakCharger { watts: charger_w });
            }
        } else {
            self.carregador_fraco_disparado = false;
        }

        out
    }

    /// Avalia a saúde dos SSDs (leitura SMART do helper). Cada alerta dispara uma vez e só
    /// rearma com histerese; erros de mídia avisam quando a contagem sobe.
    pub fn evaluate_ssd(&mut self, dispositivos: &[SsdDevice]) -> Vec<Alert> {
        let mut out = Vec::new();
        for d in dispositivos.iter().filter(|d| d.error.is_none()) {
            let f = self.ssd.entry(d.device.clone()).or_default();
            if let Some(p) = d.percentage_used {
                if p >= SSD_DESGASTE_ALERTA && !f.desgaste {
                    f.desgaste = true;
                    out.push(Alert::SsdWear(p.min(255) as u8));
                } else if p < SSD_DESGASTE_REARME {
                    f.desgaste = false;
                }
            }
            if let (Some(spare), Some(limite)) = (d.available_spare, d.available_spare_threshold) {
                if spare < limite && !f.reserva {
                    f.reserva = true;
                    out.push(Alert::SsdSpareLow(spare.min(255) as u8));
                } else if spare >= limite + SSD_RESERVA_HISTERESE {
                    f.reserva = false;
                }
            }
            if let Some(n) = d.media_errors.filter(|n| *n > f.erros_vistos) {
                out.push(Alert::SsdMediaErrors(n));
                f.erros_vistos = n;
            }
            if let Some(c) = d.critical_warning {
                if c != 0 && !f.critico {
                    f.critico = true;
                    out.push(Alert::SsdCriticalWarning);
                } else if c == 0 {
                    f.critico = false;
                }
            }
        }
        out
    }

    fn bateria(&mut self, cfg: &NotifyConfig, b: &BatteryInfo, out: &mut Vec<Alert>) {
        let limite = f32::from(cfg.battery_low_percent);
        if b.status == ChargeStatus::Discharging
            && b.percent <= limite
            && !self.bateria_baixa_disparada
        {
            self.bateria_baixa_disparada = true;
            out.push(Alert::BatteryLow(b.percent.round().clamp(0.0, 100.0) as u8));
        } else if self.bateria_baixa_disparada && b.percent >= limite + HISTERESE_PERCENT {
            self.bateria_baixa_disparada = false;
        }

        let cheia = b.status == ChargeStatus::Full;
        if cfg.battery_full_reminder && cheia && !self.cheia_disparada {
            self.cheia_disparada = true;
            out.push(Alert::BatteryFull);
        } else if !cheia {
            self.cheia_disparada = false;
        }

        if let Some(ciclos) = b.cycle_count {
            if cfg.cycles_warn_above > 0
                && ciclos >= cfg.cycles_warn_above
                && !self.ciclos_disparados
            {
                self.ciclos_disparados = true;
                out.push(Alert::HighCycles(ciclos));
            } else if ciclos < cfg.cycles_warn_above {
                self.ciclos_disparados = false;
            }
        }
    }

    fn temperaturas(&mut self, cfg: &NotifyConfig, sensors: &[Sensor], out: &mut Vec<Alert>) {
        let limite = cfg.temp_high_celsius;
        let alvos = sensores_de_alerta(sensors);
        // Desarma só quando o sensor esfria 5 °C abaixo do limite (ou some).
        self.temperaturas_disparadas.retain(|label| {
            alvos
                .iter()
                .find(|s| &s.label == label)
                .is_some_and(|s| s.celsius > limite - HISTERESE_CELSIUS)
        });
        for s in &alvos {
            if s.celsius >= limite && !self.temperaturas_disparadas.contains(&s.label) {
                self.temperaturas_disparadas.insert(s.label.clone());
                out.push(Alert::TempHigh {
                    label: s.label.clone(),
                    celsius: s.celsius,
                });
            }
        }
    }
}

/// Sensores que geram alerta de temperatura. Os núcleos individuais são ignorados quando
/// há a leitura do pacote (que é a mais alta ou igual a qualquer núcleo); senão um pico
/// geraria um alerta por núcleo. Sem pacote, o núcleo mais quente vira um único alerta.
pub(crate) fn sensores_de_alerta(sensors: &[Sensor]) -> Vec<Sensor> {
    let mut alvos: Vec<Sensor> = sensors
        .iter()
        .filter(|s| !s.label.starts_with("Núcleo "))
        .cloned()
        .collect();
    if !alvos
        .iter()
        .any(|s| s.label == crate::thermal::CPU_PACKAGE_LABEL)
    {
        let mais_quente = sensors
            .iter()
            .filter(|s| s.label.starts_with("Núcleo "))
            .max_by(|a, b| a.celsius.total_cmp(&b.celsius));
        if let Some(n) = mais_quente {
            alvos.push(Sensor {
                label: "CPU (núcleo mais quente)".into(),
                celsius: n.celsius,
                critical: n.critical,
            });
        }
    }
    alvos
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery::ChargeStatus;

    fn ssd(
        pct: Option<u32>,
        spare: Option<u32>,
        media: Option<u64>,
        critico: Option<u32>,
    ) -> SsdDevice {
        SsdDevice {
            device: "/dev/nvme0".into(),
            percentage_used: pct,
            available_spare: spare,
            available_spare_threshold: Some(10),
            media_errors: media,
            critical_warning: critico,
            ..SsdDevice::default()
        }
    }

    #[test]
    fn ssd_alertas_com_antirrepeticao() {
        let mut t = AlertTracker::new();
        assert_eq!(
            t.evaluate_ssd(&[ssd(Some(81), Some(100), Some(0), Some(0))]),
            vec![Alert::SsdWear(81)]
        );
        assert!(
            t.evaluate_ssd(&[ssd(Some(82), Some(100), Some(0), Some(0))])
                .is_empty()
        );
        // Cai para 78: ainda armado (histerese em 75).
        assert!(
            t.evaluate_ssd(&[ssd(Some(78), Some(100), Some(0), Some(0))])
                .is_empty()
        );
        assert_eq!(
            t.evaluate_ssd(&[ssd(Some(70), Some(5), Some(0), Some(0))]),
            vec![Alert::SsdSpareLow(5)]
        );
        // Erros de mídia só avisam quando a contagem sobe.
        assert_eq!(
            t.evaluate_ssd(&[ssd(Some(70), Some(100), Some(3), Some(0))]),
            vec![Alert::SsdMediaErrors(3)]
        );
        assert!(
            t.evaluate_ssd(&[ssd(Some(70), Some(100), Some(3), Some(0))])
                .is_empty()
        );
        assert_eq!(
            t.evaluate_ssd(&[ssd(Some(70), Some(100), Some(3), Some(4))]),
            vec![Alert::SsdCriticalWarning]
        );
    }

    #[test]
    fn ssd_com_erro_nao_gera_alerta() {
        let mut t = AlertTracker::new();
        let com_erro = SsdDevice {
            error: Some("smartctl ausente".into()),
            percentage_used: Some(99),
            ..SsdDevice::default()
        };
        assert!(t.evaluate_ssd(&[com_erro]).is_empty());
    }

    #[test]
    fn pico_com_pacote_e_nucleos_gera_um_alerta() {
        let cfg = NotifyConfig::default(); // limite 90
        let mut t = AlertTracker::new();
        let quentes = vec![
            sensor("CPU (pacote)", 95.0),
            sensor("Núcleo 0", 93.0),
            sensor("Núcleo 1", 94.0),
            sensor("Núcleo 2", 92.0),
        ];
        let a = t.evaluate(&cfg, None, &quentes, ChargerVerdict::None, 0.0);
        assert_eq!(
            a,
            vec![Alert::TempHigh {
                label: "CPU (pacote)".into(),
                celsius: 95.0
            }]
        );
        assert!(
            t.evaluate(&cfg, None, &quentes, ChargerVerdict::None, 0.0)
                .is_empty()
        );
    }

    #[test]
    fn sem_pacote_alerta_o_nucleo_mais_quente() {
        let cfg = NotifyConfig::default();
        let mut t = AlertTracker::new();
        let s = vec![
            sensor("Núcleo 0", 91.0),
            sensor("Núcleo 1", 96.0),
            sensor("Núcleo 2", 92.0),
        ];
        let a = t.evaluate(&cfg, None, &s, ChargerVerdict::None, 0.0);
        assert_eq!(
            a,
            vec![Alert::TempHigh {
                label: "CPU (núcleo mais quente)".into(),
                celsius: 96.0
            }]
        );
    }

    fn bateria(percent: f32, status: ChargeStatus, ciclos: Option<u32>) -> BatteryInfo {
        BatteryInfo {
            name: "BAT0".into(),
            percent,
            status,
            energy_now_wh: 0.0,
            energy_full_wh: 0.0,
            energy_full_design_wh: 0.0,
            health_percent: 0.0,
            cycle_count: ciclos,
            power_w: 0.0,
            voltage_v: 0.0,
            voltage_min_design_v: 0.0,
            time_remaining_min: None,
            technology: String::new(),
            manufacturer: String::new(),
            model: String::new(),
            serial: String::new(),
            charge_type: None,
            conservation_mode: None,
            ac_online: false,
        }
    }

    fn sensor(label: &str, c: f32) -> Sensor {
        Sensor {
            label: label.into(),
            celsius: c,
            critical: None,
        }
    }

    #[test]
    fn bateria_baixa_com_histerese() {
        let cfg = NotifyConfig::default(); // limite 15
        let mut t = AlertTracker::new();
        let a = t.evaluate(
            &cfg,
            Some(&bateria(14.0, ChargeStatus::Discharging, None)),
            &[],
            ChargerVerdict::None,
            0.0,
        );
        assert_eq!(a, vec![Alert::BatteryLow(14)]);
        // Sem repetir enquanto continua baixa.
        let a = t.evaluate(
            &cfg,
            Some(&bateria(13.0, ChargeStatus::Discharging, None)),
            &[],
            ChargerVerdict::None,
            0.0,
        );
        assert!(a.is_empty());
        // Subiu pouco (17%): ainda desarmado.
        t.evaluate(
            &cfg,
            Some(&bateria(17.0, ChargeStatus::Discharging, None)),
            &[],
            ChargerVerdict::None,
            0.0,
        );
        let a = t.evaluate(
            &cfg,
            Some(&bateria(13.0, ChargeStatus::Discharging, None)),
            &[],
            ChargerVerdict::None,
            0.0,
        );
        assert!(a.is_empty());
        // Subiu 5 pontos acima do limite (20%) e voltou a cair: realerta.
        t.evaluate(
            &cfg,
            Some(&bateria(20.0, ChargeStatus::Charging, None)),
            &[],
            ChargerVerdict::None,
            0.0,
        );
        let a = t.evaluate(
            &cfg,
            Some(&bateria(15.0, ChargeStatus::Discharging, None)),
            &[],
            ChargerVerdict::None,
            0.0,
        );
        assert_eq!(a, vec![Alert::BatteryLow(15)]);
    }

    #[test]
    fn temperatura_com_histerese_de_5_graus() {
        let cfg = NotifyConfig::default(); // limite 90
        let mut t = AlertTracker::new();
        let a = t.evaluate(
            &cfg,
            None,
            &[sensor("CPU (pacote)", 91.0)],
            ChargerVerdict::None,
            0.0,
        );
        assert_eq!(
            a,
            vec![Alert::TempHigh {
                label: "CPU (pacote)".into(),
                celsius: 91.0
            }]
        );
        // Cai para 88: ainda não rearma (precisa cair abaixo de 85).
        assert!(
            t.evaluate(
                &cfg,
                None,
                &[sensor("CPU (pacote)", 88.0)],
                ChargerVerdict::None,
                0.0
            )
            .is_empty()
        );
        assert!(
            t.evaluate(
                &cfg,
                None,
                &[sensor("CPU (pacote)", 92.0)],
                ChargerVerdict::None,
                0.0
            )
            .is_empty()
        );
        assert!(
            t.evaluate(
                &cfg,
                None,
                &[sensor("CPU (pacote)", 84.0)],
                ChargerVerdict::None,
                0.0
            )
            .is_empty()
        );
        let a = t.evaluate(
            &cfg,
            None,
            &[sensor("CPU (pacote)", 95.0)],
            ChargerVerdict::None,
            0.0,
        );
        assert_eq!(a.len(), 1);
    }

    #[test]
    fn carregador_fraco_e_ciclos_uma_vez() {
        let cfg = NotifyConfig::default();
        let mut t = AlertTracker::new();
        let a = t.evaluate(
            &cfg,
            Some(&bateria(50.0, ChargeStatus::Charging, Some(850))),
            &[],
            ChargerVerdict::Weak,
            30.0,
        );
        assert!(a.contains(&Alert::WeakCharger { watts: 30.0 }));
        assert!(a.contains(&Alert::HighCycles(850)));
        assert!(
            t.evaluate(
                &cfg,
                Some(&bateria(51.0, ChargeStatus::Charging, Some(850))),
                &[],
                ChargerVerdict::Weak,
                30.0
            )
            .is_empty()
        );
        // Carregador bom e de volta fraco: realerta.
        t.evaluate(&cfg, None, &[], ChargerVerdict::Ok, 65.0);
        let a = t.evaluate(&cfg, None, &[], ChargerVerdict::Weak, 30.0);
        assert_eq!(a, vec![Alert::WeakCharger { watts: 30.0 }]);
    }

    #[test]
    fn desligado_nao_alerta() {
        let cfg = NotifyConfig {
            enabled: false,
            ..Default::default()
        };
        let mut t = AlertTracker::new();
        assert!(
            t.evaluate(
                &cfg,
                Some(&bateria(1.0, ChargeStatus::Discharging, None)),
                &[sensor("x", 99.0)],
                ChargerVerdict::Weak,
                1.0
            )
            .is_empty()
        );
    }

    #[test]
    fn cheia_so_com_lembrete_ativo() {
        let cfg = NotifyConfig {
            battery_full_reminder: true,
            ..Default::default()
        };
        let mut t = AlertTracker::new();
        let a = t.evaluate(
            &cfg,
            Some(&bateria(100.0, ChargeStatus::Full, None)),
            &[],
            ChargerVerdict::None,
            0.0,
        );
        assert_eq!(a, vec![Alert::BatteryFull]);
        assert!(
            t.evaluate(
                &cfg,
                Some(&bateria(100.0, ChargeStatus::Full, None)),
                &[],
                ChargerVerdict::None,
                0.0
            )
            .is_empty()
        );
        let off = NotifyConfig::default();
        let mut t2 = AlertTracker::new();
        assert!(
            t2.evaluate(
                &off,
                Some(&bateria(100.0, ChargeStatus::Full, None)),
                &[],
                ChargerVerdict::None,
                0.0
            )
            .is_empty()
        );
    }
}
