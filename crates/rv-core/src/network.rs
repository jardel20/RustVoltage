//! SSID Wi-Fi atual via NetworkManager (D-Bus de sistema), usado pelas regras.
use zbus::OwnedObjectPath;

use crate::Result;

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const NM_DEVICE_TYPE_WIFI: u32 = 2;

/// SSID da conexão principal, se for Wi-Fi. `None` se a conexão principal não for Wi-Fi
/// ou se não houver conexão. Prefere o SSID do ponto de acesso; sem ele, o nome da conexão.
pub async fn current_ssid(conn: &zbus::Connection) -> Result<Option<String>> {
    let nm = zbus::Proxy::new(conn, NM, NM_PATH, NM).await?;
    let primaria: OwnedObjectPath = nm.get_property("PrimaryConnection").await?;
    if primaria.as_str() == "/" {
        return Ok(None);
    }
    let ativa = zbus::Proxy::new(conn, NM, primaria.as_str(), NM_ACTIVE).await?;
    let tipo: String = ativa.get_property("Type").await?;
    if tipo != "802-11-wireless" {
        return Ok(None);
    }
    let dispositivos: Vec<OwnedObjectPath> =
        ativa.get_property("Devices").await.unwrap_or_default();
    for dev in dispositivos {
        let info = zbus::Proxy::new(conn, NM, dev.as_str(), NM_DEVICE).await?;
        if info.get_property::<u32>("DeviceType").await.unwrap_or(0) != NM_DEVICE_TYPE_WIFI {
            continue;
        }
        let wifi = zbus::Proxy::new(conn, NM, dev.as_str(), NM_WIRELESS).await?;
        let ap: Option<OwnedObjectPath> = wifi
            .get_property("ActiveAccessPoint")
            .await
            .ok()
            .filter(|p: &OwnedObjectPath| p.as_str() != "/");
        if let Some(ap) = ap {
            let ap_proxy = zbus::Proxy::new(conn, NM, ap.as_str(), NM_AP).await?;
            let ssid: Vec<u8> = ap_proxy.get_property("Ssid").await?;
            if let Ok(texto) = String::from_utf8(ssid) {
                return Ok(Some(texto));
            }
        }
    }
    let id: String = ativa.get_property("Id").await?;
    Ok(Some(id))
}
