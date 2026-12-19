//! Descoberta do que esta máquina oferece. A GUI só mostra o que estiver aqui.
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::battery;
use crate::sysfs::{SysfsRoot, parse_bracketed};

/// Atributo "Flip to Boot" do firmware (`firmware-attributes`), se a máquina expõe um.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlipToBootInfo {
    /// Nome do atributo no kernel (ex.: `FlipToBoot`).
    pub attribute: String,
    /// Estado atual; `None` se o valor não for reconhecido.
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub battery: bool,
    /// Valores aceitos por `charge_types` (ex.: ["Fast","Standard","Long_Life"]); vazio se ausente.
    pub charge_types: Vec<String>,
    /// `conservation_mode` existe (usado só se `charge_types` estiver vazio).
    pub conservation_mode: bool,
    /// Limiar percentual (`charge_control_end_threshold`) — ausente no 83GM.
    pub charge_threshold: bool,
    pub power_profiles_daemon: bool,
    /// Perfis de `platform_profile_choices` (fallback sem PPD).
    pub platform_profiles: Vec<String>,
    pub fn_lock: bool,
    pub camera_power: bool,
    pub usb_charging: bool,
    pub fan_mode: bool,
    pub kbd_backlight: bool,
    pub kbd_backlight_max: u32,
    pub micmute_led: bool,
    pub display_backlight: Option<String>,
    pub cpu_epp: Vec<String>,
    pub intel_pstate: bool,
    pub usbc_ports: usize,
    /// Portas Type-C (`/sys/class/typec/portN`), com ou sem UCSI.
    pub typec_ports: usize,
    pub tlp_active: bool,
    /// "Flip to Boot", se o firmware expuser o atributo (ver `rv_dbus::firmware`).
    pub flip_to_boot: Option<FlipToBootInfo>,
}

const POWER_SUPPLY: &str = "/sys/class/power_supply";
const TYPEC: &str = "/sys/class/typec";
const LEDS: &str = "/sys/class/leds";
const BACKLIGHT: &str = "/sys/class/backlight";
const PLATFORM_PROFILE_CHOICES: &str = "/sys/firmware/acpi/platform_profile_choices";
const POLICY0: &str = "/sys/devices/system/cpu/cpufreq/policy0";

/// Consulta o que a máquina oferece usando apenas sysfs (síncrono, barato).
///
/// `power_profiles_daemon` fica `false` aqui; use [`probe_dbus`] para verificar o
/// barramento de sistema.
pub fn probe(root: &SysfsRoot) -> Capabilities {
    let mut caps = Capabilities::default();

    // Bateria e modos de carga.
    if let Some(bat) = battery::battery_dir(root) {
        caps.battery = true;
        if let Some(texto) = root.read_string(bat.join("charge_types")) {
            caps.charge_types = parse_bracketed(&texto).0;
        }
        caps.charge_threshold = root.exists(bat.join("charge_control_end_threshold"));
    }

    // ideapad_acpi: conservação, Fn Lock, câmera, USB, ventilador.
    if let Some(dev) = root.find_ideapad_device() {
        caps.conservation_mode = root.exists(dev.join("conservation_mode"));
        caps.fn_lock = root.exists(dev.join("fn_lock"));
        caps.camera_power = root.exists(dev.join("camera_power"));
        caps.usb_charging = root.exists(dev.join("usb_charging"));
        caps.fan_mode = root.exists(dev.join("fan_mode"));
    }

    // Perfil de plataforma (ACPI) e CPU.
    caps.platform_profiles = root
        .read_string(PLATFORM_PROFILE_CHOICES)
        .map(|t| t.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    caps.cpu_epp = root
        .read_string(format!(
            "{POLICY0}/energy_performance_available_preferences"
        ))
        .map(|t| t.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    caps.intel_pstate = root.exists("/sys/devices/system/cpu/intel_pstate");

    // LEDs: teclado e mic mute.
    if let Some(kbd) = root
        .dirs_matching(LEDS, "platform::", "kbd_backlight")
        .into_iter()
        .next()
    {
        caps.kbd_backlight = true;
        caps.kbd_backlight_max = root
            .read_u64(kbd.join("max_brightness"))
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
    }
    caps.micmute_led = !root.dirs_matching(LEDS, "platform::", "micmute").is_empty();

    // Brilho da tela (primeiro dispositivo em ordem alfabética, ex.: intel_backlight).
    caps.display_backlight = root
        .list_dir(BACKLIGHT)
        .into_iter()
        .find(|n| root.exists(Path::new(BACKLIGHT).join(n).join("brightness")));

    // Carregadores USB-C (UCSI).
    caps.usbc_ports = root
        .dirs_matching(POWER_SUPPLY, "ucsi-source-psy-", "")
        .len();
    caps.typec_ports = root
        .list_dir(TYPEC)
        .iter()
        .filter(|n| {
            n.strip_prefix("port")
                .is_some_and(|r| r.parse::<u32>().is_ok())
        })
        .count();

    caps.flip_to_boot = probe_flip_to_boot(root);

    // TLP: heurística barata — o TLP mantém seu estado em /run/tlp enquanto ativo.
    caps.tlp_active = root.exists("/run/tlp");

    caps
}

const FIRMWARE_ATTRIBUTES: &str = "/sys/class/firmware-attributes";

/// Procura "Flip to Boot" em `firmware-attributes/*/attributes/*`. Só conta atributos do
/// tipo `enumeration` com um par ligado/desligado reconhecível.
pub fn probe_flip_to_boot(root: &SysfsRoot) -> Option<FlipToBootInfo> {
    for dev in root.list_dir(FIRMWARE_ATTRIBUTES) {
        let attrs = Path::new(FIRMWARE_ATTRIBUTES).join(&dev).join("attributes");
        for nome in root.list_dir(&attrs) {
            if !rv_dbus::firmware::is_flip_to_boot(&nome) {
                continue;
            }
            let dir = attrs.join(&nome);
            if root.read_string(dir.join("type")).as_deref() != Some("enumeration") {
                continue;
            }
            let possiveis = rv_dbus::firmware::parse_possible(
                &root
                    .read_string(dir.join("possible_values"))
                    .unwrap_or_default(),
            );
            if rv_dbus::firmware::flip_value(&possiveis, true).is_none()
                || rv_dbus::firmware::flip_value(&possiveis, false).is_none()
            {
                continue;
            }
            let enabled = root
                .read_string(dir.join("current_value"))
                .and_then(|atual| rv_dbus::firmware::flip_state(&atual, &possiveis));
            return Some(FlipToBootInfo {
                attribute: nome,
                enabled,
            });
        }
    }
    None
}

/// Completa `power_profiles_daemon` consultando o barramento de sistema: verdadeiro se
/// `org.freedesktop.UPower.PowerProfiles` ou o legado `net.hadess.PowerProfiles` tiver dono
/// ou puder ser ativado pelo D-Bus.
pub async fn probe_dbus(caps: &mut Capabilities, conn: &zbus::Connection) -> crate::Result<()> {
    let dbus = zbus::fdo::DBusProxy::new(conn).await?;
    let ativos = dbus.list_activatable_names().await.unwrap_or_default();
    let mut encontrado = false;
    for nome in [crate::power::PPD_NAME, crate::power::PPD_LEGACY_NAME] {
        let bus_name = zbus::names::BusName::try_from(nome)?;
        let tem_dono = dbus.name_has_owner(bus_name).await.unwrap_or(false);
        let ativavel = ativos.iter().any(|n| n.as_str() == nome);
        encontrado |= tem_dono || ativavel;
    }
    caps.power_profiles_daemon = encontrado;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn maquina_vazia() {
        let f = Fake::new();
        let c = probe(&f.root);
        assert_eq!(c, Capabilities::default());
    }

    #[test]
    fn maquina_parecida_com_o_83gm() {
        let f = Fake::new();
        f.file("/sys/class/power_supply/BAT0/type", "Battery\n")
            .file(
                "/sys/class/power_supply/BAT0/charge_types",
                "Fast Standard [Long_Life]\n",
            )
            .file(
                "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/conservation_mode",
                "1\n",
            )
            .file(
                "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/fn_lock",
                "0\n",
            )
            .file(
                "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/camera_power",
                "1\n",
            )
            .file(
                "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/usb_charging",
                "1\n",
            )
            .file(
                "/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00/fan_mode",
                "1\n",
            )
            .file(
                "/sys/firmware/acpi/platform_profile_choices",
                "low-power balanced performance\n",
            )
            .file(
                "/sys/class/leds/platform::kbd_backlight/max_brightness",
                "2\n",
            )
            .file("/sys/class/leds/platform::micmute/brightness", "0\n")
            .file("/sys/class/backlight/intel_backlight/brightness", "100\n")
            .file(
                "/sys/class/power_supply/ucsi-source-psy-USBC000:001/online",
                "1\n",
            )
            .file(
                "/sys/devices/system/cpu/cpufreq/policy0/energy_performance_available_preferences",
                "default performance balance_performance balance_power power\n",
            )
            .dir("/sys/devices/system/cpu/intel_pstate");
        let c = probe(&f.root);
        assert!(c.battery);
        assert_eq!(c.charge_types, vec!["Fast", "Standard", "Long_Life"]);
        assert!(c.conservation_mode && c.fn_lock && c.camera_power && c.usb_charging && c.fan_mode);
        assert!(!c.charge_threshold);
        assert_eq!(
            c.platform_profiles,
            vec!["low-power", "balanced", "performance"]
        );
        assert!(c.kbd_backlight);
        assert_eq!(c.kbd_backlight_max, 2);
        assert!(c.micmute_led);
        assert_eq!(c.display_backlight.as_deref(), Some("intel_backlight"));
        assert_eq!(c.cpu_epp.len(), 5);
        assert!(c.intel_pstate);
        assert_eq!(c.usbc_ports, 1);
        assert!(!c.power_profiles_daemon);
        assert!(c.flip_to_boot.is_none(), "83GM não expõe Flip to Boot");
    }

    #[test]
    fn flip_to_boot_quando_o_firmware_expoe() {
        let f = Fake::new();
        let base = "/sys/class/firmware-attributes/thinklmi/attributes/FlipToBoot";
        f.file(&format!("{base}/type"), "enumeration\n")
            .file(&format!("{base}/possible_values"), "Enable;Disable\n")
            .file(&format!("{base}/current_value"), "Enable\n");
        let c = probe(&f.root);
        assert_eq!(
            c.flip_to_boot,
            Some(FlipToBootInfo {
                attribute: "FlipToBoot".into(),
                enabled: Some(true),
            })
        );
    }

    #[test]
    fn flip_ignorado_sem_valores_reconheciveis() {
        let f = Fake::new();
        let base = "/sys/class/firmware-attributes/x/attributes/FlipToBoot";
        f.file(&format!("{base}/type"), "integer\n")
            .file(&format!("{base}/possible_values"), "Enable;Disable\n");
        assert!(probe(&f.root).flip_to_boot.is_none());
    }
}
