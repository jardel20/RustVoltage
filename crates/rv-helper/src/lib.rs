//! Helper privilegiado do RustVoltage: expõe `org.rustvoltage.Helper1` no barramento
//! do sistema e faz as escritas em sysfs, com lista de permissão, polkit e estado persistido.

pub mod authz;
pub mod engine;
pub mod hwscan;
pub mod memtest;
pub mod service;
pub mod sleep;
pub mod smart;
pub mod state;
pub mod sysfs;
pub mod travel;

use std::sync::Arc;

use rv_dbus::{BUS_NAME, OBJECT_PATH};

pub use engine::{Config, Engine, Tools};

/// Versão do crate, exposta na propriedade `Version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Registra a interface e o nome, conecta o motor ao barramento e reaplica o estado.
/// O `builder` define o barramento (sistema, sessão, endereço de teste).
pub async fn serve(
    builder: zbus::connection::Builder<'_>,
    engine: Arc<Engine>,
) -> zbus::Result<zbus::Connection> {
    let conn = builder
        .serve_at(
            OBJECT_PATH,
            service::HelperService::new(Arc::clone(&engine)),
        )
        .name(BUS_NAME)
        .build()
        .await?;
    engine.attach(conn.clone());
    engine.startup().await;
    Ok(conn)
}
