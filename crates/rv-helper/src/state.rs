//! Estado desejado persistido em JSON (`$STATE_DIRECTORY/state.json`).
//!
//! A gravação é atômica: escreve em `state.json.tmp`, faz `fsync`, renomeia sobre
//! `state.json` e sincroniza o diretório. Uma queda de energia no meio não deixa
//! um arquivo truncado.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use rv_dbus::DiagnosticResult;
use serde::{Deserialize, Serialize};

const STATE_FILE: &str = "state.json";
const TMP_FILE: &str = "state.json.tmp";
const CORRUPT_FILE: &str = "state.json.corrupt";

/// Conteúdo gravado em disco.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Persisted {
    /// Último valor aplicado por chave (`SettingKey::as_str` → valor gravado).
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// Modo viagem ativo, se houver.
    #[serde(default)]
    pub travel: Option<Travel>,
    /// Limite de carga emulado (80..=99). `None` = desativado.
    #[serde(default)]
    pub charge_limit: Option<u8>,
    /// Limpeza de poeira do ventilador em andamento, se houver.
    #[serde(default)]
    pub fan_boost: Option<FanBoost>,
    /// Últimos resultados do Hardware Scan executados no helper, por tipo.
    #[serde(default)]
    pub last_diagnostics: BTreeMap<String, DiagnosticResult>,
}

/// Limpeza de poeira em andamento: o modo a restaurar e o prazo (UNIX, s).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanBoost {
    pub previous: String,
    pub until: u64,
}

/// Estado de um modo viagem em andamento.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Travel {
    /// Chave afetada (`charge_type` ou `conservation_mode`).
    pub key: String,
    /// Valor a restaurar quando o modo viagem terminar.
    pub previous: String,
    /// Prazo UNIX em segundos; `u64::MAX` significa "até a bateria encher".
    pub until: u64,
}

/// Carrega o estado. Arquivo ausente vira estado vazio. Arquivo corrompido é
/// movido para `state.json.corrupt` e o helper segue com estado vazio.
pub fn load(dir: &Path) -> io::Result<Persisted> {
    let path = dir.join(STATE_FILE);
    match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(state) => Ok(state),
            Err(e) => {
                tracing::warn!(erro = %e, "estado corrompido; movendo para state.json.corrupt");
                fs::rename(&path, dir.join(CORRUPT_FILE))?;
                Ok(Persisted::default())
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Persisted::default()),
        Err(e) => Err(e),
    }
}

/// Grava o estado de forma atômica.
pub fn save(dir: &Path, state: &Persisted) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let json = serde_json::to_vec_pretty(state)?;
    let tmp = dir.join(TMP_FILE);
    {
        let mut file = File::create(&tmp)?;
        file.write_all(&json)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, dir.join(STATE_FILE))?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ida_e_volta() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = Persisted::default();
        state.settings.insert("fn_lock".into(), "1".into());
        state.travel = Some(Travel {
            key: "charge_type".into(),
            previous: "Long_Life".into(),
            until: u64::MAX,
        });
        save(dir.path(), &state).unwrap();
        assert_eq!(load(dir.path()).unwrap(), state);
        assert!(!dir.path().join(TMP_FILE).exists());
    }

    #[test]
    fn estado_antigo_sem_campos_novos_carrega() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(STATE_FILE),
            br#"{"settings": {"fn_lock": "1"}, "travel": null}"#,
        )
        .unwrap();
        let estado = load(dir.path()).unwrap();
        assert_eq!(
            estado.settings.get("fn_lock").map(String::as_str),
            Some("1")
        );
        assert!(estado.charge_limit.is_none() && estado.fan_boost.is_none());
        assert!(estado.last_diagnostics.is_empty());
    }

    #[test]
    fn corrompido_vira_estado_vazio() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(STATE_FILE), b"{nao e json").unwrap();
        assert_eq!(load(dir.path()).unwrap(), Persisted::default());
        assert!(dir.path().join(CORRUPT_FILE).exists());
    }
}
