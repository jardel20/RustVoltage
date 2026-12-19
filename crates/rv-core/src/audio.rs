//! Áudio: equalizador de saída, cancelamento de ruído e modos de conferência do microfone,
//! via PipeWire, sem root e sem reiniciar o daemon do usuário.
//!
//! Uso típico (a UI chama isto fora da thread principal, pois as operações são bloqueantes):
//!
//! ```ignore
//! let mut motor = audio::AudioEngine::new(audio::default_dir().unwrap());
//! let cfg = audio::AudioConfig::default(); // ou o carregado do config.toml
//! let status = motor.apply(&cfg)?;         // idempotente
//! // ... ao sair:
//! motor.shutdown();                        // ou motor.disable_all() para remover os arquivos
//! ```
//!
//! Submódulos: `model` (configuração e presets), `conf` (arquivos do PipeWire),
//! `discovery` (`pw-dump`) e `engine` (processos filhos e padrões).

pub mod conf;
pub mod discovery;
pub mod engine;
pub mod model;

pub use discovery::{AudioDevice, AudioDevices, DeviceKind, discover, parse_pw_dump};
pub use engine::{AudioEngine, AudioStatus, default_dir};
pub use model::{
    AudioConfig, BAND_FREQS_HZ, ConferenceMode, EqGraph, InputConfig, OutputConfig, OutputPreset,
};

/// Erros do módulo de áudio. As mensagens já estão em pt-BR para exibição direta.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error(
        "o programa `{0}` não foi encontrado; confira se o PipeWire e o WirePlumber estão instalados"
    )]
    ToolMissing(&'static str),
    #[error("o PipeWire não está respondendo: {0}")]
    PipeWireUnavailable(String),
    #[error("configuração de áudio inválida: {0}")]
    InvalidConfig(String),
    #[error("dispositivo não encontrado: {0}")]
    DeviceMissing(String),
    #[error("falha ao executar {tool}: {message}")]
    Command { tool: &'static str, message: String },
    #[error("E/S em {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("saída inesperada do PipeWire: {0}")]
    Parse(String),
}

impl From<AudioError> for crate::Error {
    fn from(e: AudioError) -> Self {
        crate::Error::Config(e.to_string())
    }
}
