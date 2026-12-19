//! Configuração do usuário em `$XDG_CONFIG_HOME/rustvoltage/config.toml`.
//!
//! Gravação atômica: escreve em `config.toml.tmp`, sincroniza e renomeia por cima.
//! Arquivo corrompido: registra aviso, renomeia para `config.toml.bak` e segue com o padrão,
//! sem apagar o conteúdo original.
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Padrão: claro, para não abrir escuro antes de carregar a preferência.
    #[default]
    Light,
    /// Segue o tema do sistema (escolha explícita do usuário).
    System,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: ThemeMode,
    /// "pt_BR" | "en" | "" (= sistema).
    pub language: String,
    pub advanced_mode: bool,
    pub start_minimized_to_tray: bool,
    pub close_to_tray: bool,
    pub poll_visible_secs: u64,
    pub poll_hidden_secs: u64,
    pub history_interval_secs: u64,
    pub history_retention_days: u32,
    pub notifications: crate::notify_policy::NotifyConfig,
    pub profiles: Vec<crate::profiles::UserProfile>,
    pub rules: Vec<crate::rules::Rule>,
    /// Equalizador de saída e microfone (`[audio]`). Ausente em configs antigas = padrão.
    pub audio: crate::audio::AudioConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            language: String::new(),
            advanced_mode: false,
            start_minimized_to_tray: false,
            close_to_tray: true,
            poll_visible_secs: 2,
            poll_hidden_secs: 30,
            history_interval_secs: 60,
            history_retention_days: 90,
            notifications: Default::default(),
            profiles: Vec::new(),
            rules: Vec::new(),
            audio: Default::default(),
        }
    }
}

/// Caminho padrão: `config_dir()/config.toml` (ex.: `~/.config/rustvoltage/config.toml`).
pub fn config_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("org", "rustvoltage", "rustvoltage")
        .map(|d| d.config_dir().join("config.toml"))
}

/// Carrega do caminho padrão (ou o padrão, se não houver diretório de usuário).
pub fn load() -> Config {
    config_path().map(|p| load_from(&p)).unwrap_or_default()
}

/// Grava no caminho padrão e devolve o caminho usado.
pub fn save(cfg: &Config) -> Result<PathBuf> {
    let path = config_path()
        .ok_or_else(|| Error::Config("diretório de configuração indisponível".into()))?;
    save_to(&path, cfg)?;
    Ok(path)
}

/// Carrega um arquivo. Ausente → padrão. Corrompido → aviso, `.bak` e padrão.
pub fn load_from(path: &Path) -> Config {
    let texto = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(e) => {
            tracing::warn!(path = %path.display(), erro = %e, "não foi possível ler a configuração; usando padrão");
            return Config::default();
        }
    };
    match toml::from_str::<Config>(&texto) {
        Ok(cfg) => cfg,
        Err(e) => {
            let bak = path.with_extension("toml.bak");
            tracing::warn!(
                path = %path.display(),
                erro = %e,
                backup = %bak.display(),
                "configuração corrompida; usando padrão e preservando o arquivo como .bak"
            );
            if let Err(e) = std::fs::rename(path, &bak) {
                tracing::warn!(erro = %e, "falha ao renomear configuração corrompida");
            }
            Config::default()
        }
    }
}

/// Grava atomicamente: arquivo temporário no mesmo diretório, `fsync` e `rename`.
pub fn save_to(path: &Path, cfg: &Config) -> Result<()> {
    let texto = toml::to_string_pretty(cfg).map_err(|e| Error::Config(e.to_string()))?;
    let dir = path
        .parent()
        .ok_or_else(|| Error::Config("caminho sem diretório pai".into()))?;
    std::fs::create_dir_all(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let tmp = path.with_extension("toml.tmp");
    let io = |source| Error::Io {
        path: tmp.clone(),
        source,
    };
    {
        let mut arquivo = std::fs::File::create(&tmp).map_err(io)?;
        arquivo.write_all(texto.as_bytes()).map_err(io)?;
        arquivo.sync_all().map_err(io)?;
    }
    std::fs::rename(&tmp, path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ida_e_volta() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        let cfg = Config {
            theme: ThemeMode::Dark,
            profiles: crate::profiles::default_profiles()
                .into_iter()
                .take(1)
                .collect(),
            rules: crate::rules::default_rules(),
            ..Config::default()
        };
        save_to(&path, &cfg).unwrap();
        assert!(!path.with_extension("toml.tmp").exists());
        assert_eq!(load_from(&path), cfg);
    }

    #[test]
    fn tema_padrao_e_claro() {
        assert_eq!(Config::default().theme, ThemeMode::Light);
        assert_eq!(ThemeMode::default(), ThemeMode::Light);
    }

    #[test]
    fn ausente_usa_padrao() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_from(&dir.path().join("nada.toml")), Config::default());
    }

    #[test]
    fn corrompida_vira_bak() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "theme = [isto não é toml").unwrap();
        assert_eq!(load_from(&path), Config::default());
        assert!(!path.exists());
        assert!(dir.path().join("config.toml.bak").exists());
    }

    #[test]
    fn config_antiga_sem_audio_carrega() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "theme = \"dark\"\nadvanced_mode = true\n").unwrap();
        let cfg = load_from(&path);
        assert_eq!(cfg.theme, ThemeMode::Dark);
        assert_eq!(cfg.audio, crate::audio::AudioConfig::default());
    }

    #[test]
    fn campos_parciais_usam_padrao() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "theme = \"dark\"\n").unwrap();
        let cfg = load_from(&path);
        assert_eq!(cfg.theme, ThemeMode::Dark);
        assert_eq!(cfg.poll_visible_secs, 2);
    }
}
