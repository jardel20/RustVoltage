use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("E/S em {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("valor inesperado em {path}: {value:?}")]
    Parse {
        path: std::path::PathBuf,
        value: String,
    },
    #[error("recurso não suportado nesta máquina: {0}")]
    Unsupported(&'static str),
    #[error("D-Bus: {0}")]
    DBus(#[from] zbus::Error),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("configuração: {0}")]
    Config(String),
}

pub type Result<T> = std::result::Result<T, Error>;
