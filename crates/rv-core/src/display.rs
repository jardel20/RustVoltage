//! Brilho da tela e backlight do teclado: leitura em sysfs, escrita via
//! `org.freedesktop.login1.Session.SetBrightness` (sessão do usuário, sem root).
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::sysfs::SysfsRoot;

const BACKLIGHT: &str = "/sys/class/backlight";
const LEDS: &str = "/sys/class/leds";
const LOGIN1: &str = "org.freedesktop.login1";
const LOGIN1_SESSION_PATH: &str = "/org/freedesktop/login1/session/auto";
const LOGIN1_SESSION_IFACE: &str = "org.freedesktop.login1.Session";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brightness {
    pub subsystem: String,
    pub device: String,
    pub current: u32,
    pub max: u32,
}

/// Brilho da tela: primeiro dispositivo em `/sys/class/backlight` (ex.: `intel_backlight`).
pub fn read_display(root: &SysfsRoot) -> Option<Brightness> {
    let nome = root.list_dir(BACKLIGHT).into_iter().next()?;
    ler(root, "backlight", BACKLIGHT, &nome)
}

/// Backlight do teclado: LED `*kbd_backlight` (ex.: `platform::kbd_backlight`).
pub fn read_kbd(root: &SysfsRoot) -> Option<Brightness> {
    let nome = root
        .dirs_matching(LEDS, "", "kbd_backlight")
        .into_iter()
        .next()?;
    let nome = nome.file_name()?.to_string_lossy().into_owned();
    ler(root, "leds", LEDS, &nome)
}

fn ler(root: &SysfsRoot, subsistema: &str, base: &str, nome: &str) -> Option<Brightness> {
    let dir = std::path::Path::new(base).join(nome);
    let current = u32::try_from(root.read_u64(dir.join("brightness"))?).ok()?;
    let max = root
        .read_u64(dir.join("max_brightness"))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    Some(Brightness {
        subsystem: subsistema.to_owned(),
        device: nome.to_owned(),
        current,
        max,
    })
}

/// Define o brilho pelo logind (sem root). O valor é limitado a `b.max` quando conhecido.
pub async fn set_brightness(conn: &zbus::Connection, b: &Brightness, value: u32) -> Result<()> {
    let valor = if b.max > 0 { value.min(b.max) } else { value };
    let proxy = zbus::Proxy::new(conn, LOGIN1, LOGIN1_SESSION_PATH, LOGIN1_SESSION_IFACE).await?;
    // `call` (e não `call_noreply`) espera a resposta: a recusa do logind chega ao chamador.
    proxy
        .call::<_, _, ()>(
            "SetBrightness",
            &(b.subsystem.as_str(), b.device.as_str(), valor),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn le_tela_e_teclado() {
        let f = Fake::new();
        f.file("/sys/class/backlight/intel_backlight/brightness", "120\n")
            .file(
                "/sys/class/backlight/intel_backlight/max_brightness",
                "400\n",
            )
            .file("/sys/class/leds/platform::kbd_backlight/brightness", "1\n")
            .file(
                "/sys/class/leds/platform::kbd_backlight/max_brightness",
                "2\n",
            )
            .file("/sys/class/leds/platform::micmute/brightness", "0\n");
        let tela = read_display(&f.root).unwrap();
        assert_eq!(tela.device, "intel_backlight");
        assert_eq!((tela.current, tela.max), (120, 400));
        let kbd = read_kbd(&f.root).unwrap();
        assert_eq!(kbd.subsystem, "leds");
        assert_eq!(kbd.device, "platform::kbd_backlight");
        assert_eq!((kbd.current, kbd.max), (1, 2));
    }

    #[test]
    fn ausentes_devolvem_none() {
        let f = Fake::new();
        assert!(read_display(&f.root).is_none());
        assert!(read_kbd(&f.root).is_none());
    }
}
