//! Núcleo do RustVoltage: leitura de hardware (sysfs/D-Bus), descoberta de
//! capacidades, configuração, histórico, perfis do usuário e motor de regras.
//!
//! Regra de ouro: este crate roda como usuário comum e NUNCA grava em sysfs.
//! Escritas privilegiadas passam pelo helper via [`rv_dbus::HelperProxy`]
//! (ver [`helper`]). Brilho e backlight do teclado usam o logind (sem root).
//!
//! Todo acesso a sysfs passa por [`sysfs::SysfsRoot`], cujo diretório raiz é
//! parametrizável para testes com árvore falsa.

pub mod audio;
pub mod battery;
pub mod caps;
pub mod config;
pub mod diagnostics;
pub mod display;
pub mod error;
pub mod fan;
pub mod helper;
pub mod history;
pub mod network;
pub mod notify_policy;
pub mod power;
pub mod profiles;
pub mod rules;
pub mod snapshot;
pub mod sysfs;
pub mod system_info;
pub mod thermal;
pub mod usbc;

pub use error::{Error, Result};
