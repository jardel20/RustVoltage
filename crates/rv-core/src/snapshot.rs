//! Foto agregada do estado da máquina, pronta para a GUI e a CLI.
//!
//! A parte síncrona (sysfs) fica aqui. O perfil do power-profiles-daemon é assíncrono e
//! deve ser preenchido pelo chamador com [`crate::power::PowerProfiles::active`].
use serde::{Deserialize, Serialize};

use crate::battery::{self, BatteryInfo};
use crate::caps::Capabilities;
use crate::display::{self, Brightness};
use crate::power::{self, CpuTuning, PowerProfile};
use crate::sysfs::SysfsRoot;
use crate::thermal::{self, Sensor};
use crate::usbc::{self, ChargerSummary, ChargerVerdict, UsbcPort};

/// Limiar padrão de "carregador fraco" (W), o mesmo de `NotifyConfig::default`.
const LIMIAR_CARREGADOR_FRACO_W: f32 = 45.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub caps: Capabilities,
    pub battery: Option<BatteryInfo>,
    pub sensors: Vec<Sensor>,
    pub usbc: Vec<UsbcPort>,
    /// Resumo do carregador (tomada, porta, modo, carga) com o limiar padrão (45 W).
    /// Para outro limiar, use [`usbc::summarize`].
    pub charger: ChargerSummary,
    /// Veredito de `charger` (atalho).
    pub verdict: ChargerVerdict,
    pub cpu: CpuTuning,
    pub display: Option<Brightness>,
    pub kbd: Option<Brightness>,
    /// Preenchido pelo chamador via D-Bus (PPD); `None` nesta parte síncrona.
    pub power_profile: Option<PowerProfile>,
}

/// Lê tudo o que é síncrono (sysfs). Itens que `caps` diz não existir são pulados.
pub fn read_snapshot(root: &SysfsRoot, caps: &Capabilities) -> Snapshot {
    let battery = if caps.battery {
        battery::read(root).unwrap_or_else(|e| {
            tracing::warn!(erro = %e, "falha ao ler bateria");
            None
        })
    } else {
        None
    };
    let usbc = if caps.usbc_ports > 0 {
        usbc::read(root)
    } else {
        Vec::new()
    };
    let charger = usbc::summarize(root, battery.as_ref(), &usbc, LIMIAR_CARREGADOR_FRACO_W);
    Snapshot {
        verdict: charger.verdict,
        charger,
        battery,
        sensors: thermal::read(root),
        usbc,
        cpu: power::read_cpu_tuning(root),
        display: if caps.display_backlight.is_some() {
            display::read_display(root)
        } else {
            None
        },
        kbd: if caps.kbd_backlight {
            display::read_kbd(root)
        } else {
            None
        },
        power_profile: None,
        caps: caps.clone(),
    }
}
