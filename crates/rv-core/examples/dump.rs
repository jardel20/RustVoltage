//! Imprime em JSON o que o rv-core enxerga na máquina (somente leitura).
//!
//! Uso: `cargo run -p rv-core --example dump`
use rv_core::{caps, network, power, snapshot, sysfs::SysfsRoot, system_info};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = SysfsRoot::default();
    let mut caps = caps::probe(&root);

    let conn = zbus::Connection::system().await.ok();
    let (perfil_ppd, ssid) = match &conn {
        Some(c) => {
            // Falhas aqui são informativas: o exemplo continua sem o dado.
            caps::probe_dbus(&mut caps, c).await.ok();
            let perfil = match power::PowerProfiles::connect(c).await {
                Ok(p) => p.active().await.ok(),
                Err(_) => None,
            };
            (perfil, network::current_ssid(c).await.ok().flatten())
        }
        None => (None, None),
    };

    let mut snap = snapshot::read_snapshot(&root, &caps);
    snap.power_profile = perfil_ppd;

    let saida = serde_json::json!({
        "sistema": system_info::read(&root),
        "capacidades": caps,
        "snapshot": snap,
        "wifi_ssid": ssid,
        "platform_profile": power::read_platform_profile(&root),
    });
    println!("{}", serde_json::to_string_pretty(&saida)?);
    Ok(())
}
