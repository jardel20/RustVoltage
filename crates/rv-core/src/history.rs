//! Histórico em SQLite (`$XDG_DATA_HOME/rustvoltage/history.sqlite`).
//!
//! Schema versionado por `PRAGMA user_version` (versão atual: 1). WAL para não bloquear
//! leitores enquanto a coleta grava. Tempo em UNIX (segundos); "dia" = `ts / 86400`.
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

const VERSAO_ATUAL: i64 = 1;

const SCHEMA_V1: &str = "
CREATE TABLE IF NOT EXISTS samples (
    ts          INTEGER PRIMARY KEY,
    percent     REAL NOT NULL,
    power_w     REAL NOT NULL,
    cpu_temp_c  REAL,
    ac_online   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS health (
    day            INTEGER PRIMARY KEY,
    health_percent REAL NOT NULL,
    cycle_count    INTEGER
);
";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub ts: i64, // UNIX (s)
    pub percent: f32,
    pub power_w: f32,
    pub cpu_temp_c: Option<f32>,
    pub ac_online: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthPoint {
    pub day: i64,
    pub health_percent: f32,
    pub cycle_count: Option<u32>,
}

/// Dia (contado desde 1970-01-01) de um instante UNIX.
pub const fn day_of(ts: i64) -> i64 {
    ts.div_euclid(86_400)
}

pub struct History {
    conn: rusqlite::Connection,
}

impl History {
    /// Abre (ou cria) o banco no caminho dado, com WAL e migração de schema.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| Error::Io {
                path: dir.to_path_buf(),
                source,
            })?;
        }
        let conn = rusqlite::Connection::open(path)?;
        Self::init(conn)
    }

    /// Banco no diretório de dados do usuário (`data_dir()/history.sqlite`).
    pub fn open_default() -> Result<Self> {
        let dirs = directories::ProjectDirs::from("org", "rustvoltage", "rustvoltage")
            .ok_or(Error::Unsupported("diretório de dados do usuário"))?;
        Self::open(&dirs.data_dir().join("history.sqlite"))
    }

    /// Banco temporário em memória (testes).
    pub fn open_in_memory() -> Result<Self> {
        Self::init(rusqlite::Connection::open_in_memory()?)
    }

    fn init(conn: rusqlite::Connection) -> Result<Self> {
        // WAL não se aplica a `:memory:`, mas o pragma é inofensivo nesse caso.
        let _modo: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        let versao: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if versao < 1 {
            conn.execute_batch(SCHEMA_V1)?;
        }
        if versao < VERSAO_ATUAL {
            conn.pragma_update(None, "user_version", VERSAO_ATUAL)?;
        }
        Ok(Self { conn })
    }

    /// Versão do schema gravada no banco.
    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Grava (ou substitui) uma amostra com o mesmo `ts`.
    pub fn insert(&self, s: &Sample) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO samples (ts, percent, power_w, cpu_temp_c, ac_online)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![s.ts, s.percent, s.power_w, s.cpu_temp_c, s.ac_online],
        )?;
        Ok(())
    }

    /// Amostras com `from <= ts < to`, em ordem crescente.
    pub fn range(&self, from: i64, to: i64) -> Result<Vec<Sample>> {
        let mut st = self.conn.prepare(
            "SELECT ts, percent, power_w, cpu_temp_c, ac_online FROM samples
             WHERE ts >= ?1 AND ts < ?2 ORDER BY ts",
        )?;
        let linhas = st.query_map(rusqlite::params![from, to], |r| {
            Ok(Sample {
                ts: r.get(0)?,
                percent: r.get::<_, f64>(1)? as f32,
                power_w: r.get::<_, f64>(2)? as f32,
                cpu_temp_c: r.get::<_, Option<f64>>(3)?.map(|t| t as f32),
                ac_online: r.get::<_, i64>(4)? != 0,
            })
        })?;
        Ok(linhas.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Reduz o intervalo `[from, to)` a no máximo `buckets` amostras, cada uma a média
    /// do seu balde de tempo. Temperatura média só entre valores presentes; `ac_online`
    /// vale se estava na tomada na maior parte do balde.
    pub fn downsample(&self, from: i64, to: i64, buckets: usize) -> Result<Vec<Sample>> {
        if buckets == 0 || to <= from {
            return Ok(Vec::new());
        }
        let amostras = self.range(from, to)?;
        let largura = (to - from) as i128;
        let mut baldes: Vec<Vec<&Sample>> = vec![Vec::new(); buckets];
        for s in &amostras {
            let idx = ((i128::from(s.ts - from)) * buckets as i128 / largura) as usize;
            baldes[idx.min(buckets - 1)].push(s);
        }
        Ok(baldes
            .into_iter()
            .filter(|b| !b.is_empty())
            .map(|b| {
                let n = b.len() as f64;
                let temps: Vec<f64> = b
                    .iter()
                    .filter_map(|s| s.cpu_temp_c.map(f64::from))
                    .collect();
                Sample {
                    ts: (b.iter().map(|s| s.ts as f64).sum::<f64>() / n).round() as i64,
                    percent: (b.iter().map(|s| f64::from(s.percent)).sum::<f64>() / n) as f32,
                    power_w: (b.iter().map(|s| f64::from(s.power_w)).sum::<f64>() / n) as f32,
                    cpu_temp_c: if temps.is_empty() {
                        None
                    } else {
                        Some((temps.iter().sum::<f64>() / temps.len() as f64) as f32)
                    },
                    ac_online: b.iter().filter(|s| s.ac_online).count() * 2 >= b.len(),
                }
            })
            .collect())
    }

    /// Registra (ou substitui) a saúde do dia `day` (ver [`day_of`]).
    pub fn record_health(&self, day: i64, health_percent: f32, cycles: Option<u32>) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO health (day, health_percent, cycle_count) VALUES (?1, ?2, ?3)",
            rusqlite::params![day, health_percent, cycles.map(i64::from)],
        )?;
        Ok(())
    }

    /// Pontos de saúde por dia, do mais antigo ao mais recente.
    pub fn health_trend(&self) -> Result<Vec<HealthPoint>> {
        let mut st = self
            .conn
            .prepare("SELECT day, health_percent, cycle_count FROM health ORDER BY day")?;
        let linhas = st.query_map([], |r| {
            Ok(HealthPoint {
                day: r.get(0)?,
                health_percent: r.get::<_, f64>(1)? as f32,
                cycle_count: r
                    .get::<_, Option<i64>>(2)?
                    .and_then(|c| u32::try_from(c).ok()),
            })
        })?;
        Ok(linhas.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Remove amostras anteriores a `retention_days` dias atrás. Devolve quantas saíram.
    pub fn prune(&self, retention_days: u32) -> Result<usize> {
        let agora = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.prune_before(agora - i64::from(retention_days) * 86_400)
    }

    /// Remove amostras com `ts < corte`. Devolve quantas saíram.
    pub fn prune_before(&self, corte: i64) -> Result<usize> {
        Ok(self
            .conn
            .execute("DELETE FROM samples WHERE ts < ?1", [corte])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amostra(ts: i64, percent: f32, temp: Option<f32>, ac: bool) -> Sample {
        Sample {
            ts,
            percent,
            power_w: 10.0,
            cpu_temp_c: temp,
            ac_online: ac,
        }
    }

    #[test]
    fn schema_e_insercao() {
        let h = History::open_in_memory().unwrap();
        assert_eq!(h.schema_version().unwrap(), VERSAO_ATUAL);
        h.insert(&amostra(100, 50.0, Some(60.0), true)).unwrap();
        h.insert(&amostra(100, 51.0, None, false)).unwrap(); // substitui
        h.insert(&amostra(200, 52.0, None, false)).unwrap();
        let r = h.range(0, 150).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].percent, 51.0);
        assert_eq!(h.range(0, 1000).unwrap().len(), 2);
    }

    #[test]
    fn downsample_faz_medias() {
        let h = History::open_in_memory().unwrap();
        for ts in 0..100 {
            h.insert(&amostra(
                ts,
                ts as f32,
                if ts % 2 == 0 { Some(40.0) } else { None },
                ts < 50,
            ))
            .unwrap();
        }
        let d = h.downsample(0, 100, 4).unwrap();
        assert_eq!(d.len(), 4);
        assert!((d[0].percent - 12.0).abs() < 0.6); // média de 0..24
        assert!(d[0].ac_online && !d[3].ac_online);
        assert_eq!(d[0].cpu_temp_c, Some(40.0));
        assert!(h.downsample(0, 100, 0).unwrap().is_empty());
    }

    #[test]
    fn saude_e_poda() {
        let h = History::open_in_memory().unwrap();
        h.record_health(day_of(1_700_000_000), 88.5, Some(120))
            .unwrap();
        h.record_health(day_of(1_700_000_000) - 1, 89.0, None)
            .unwrap();
        let t = h.health_trend().unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].cycle_count, Some(120));
        h.insert(&amostra(10, 1.0, None, false)).unwrap();
        h.insert(&amostra(1000, 1.0, None, false)).unwrap();
        assert_eq!(h.prune_before(500).unwrap(), 1);
        assert_eq!(h.range(0, 10_000).unwrap().len(), 1);
    }

    #[test]
    fn arquivo_reabre_sem_perder_dados() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.sqlite");
        {
            let h = History::open(&path).unwrap();
            h.insert(&amostra(5, 70.0, None, true)).unwrap();
        }
        let h = History::open(&path).unwrap();
        assert_eq!(h.range(0, 10).unwrap().len(), 1);
        assert_eq!(h.schema_version().unwrap(), VERSAO_ATUAL);
    }
}
