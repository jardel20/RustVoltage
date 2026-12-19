//! Histórico em SQLite (`$XDG_DATA_HOME/rustvoltage/history.sqlite`).
//!
//! Histórico em SQLite.
//!
//! Schema versionado por `PRAGMA user_version` (versão atual: 2):
//! - v1: `samples` (bateria, potência, temperatura) e `health` (saúde por dia).
//! - v2: `ssd_health`, uma amostra por dispositivo e dia, lida do helper (SMART).
//!
//! A migração roda dentro de uma transação. WAL para não bloquear leitores enquanto a
//! coleta grava. Tempo em UNIX (segundos); "dia" = `ts / 86400`.
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rv_dbus::SsdDevice;
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

const VERSAO_ATUAL: i64 = 2;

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

const SCHEMA_V2: &str = "
CREATE TABLE IF NOT EXISTS ssd_health (
    device             TEXT NOT NULL,
    day                INTEGER NOT NULL,
    percentage_used    INTEGER,
    data_written_bytes INTEGER,
    data_read_bytes    INTEGER,
    power_on_hours     INTEGER,
    media_errors       INTEGER,
    available_spare    INTEGER,
    temperature_c      REAL,
    PRIMARY KEY (device, day)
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

    fn init(mut conn: rusqlite::Connection) -> Result<Self> {
        // WAL não se aplica a `:memory:`, mas o pragma é inofensivo nesse caso.
        let _modo: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        let versao: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if versao < VERSAO_ATUAL {
            // Tudo ou nada: uma migração interrompida não deixa o schema pela metade.
            let tx = conn.transaction()?;
            if versao < 1 {
                tx.execute_batch(SCHEMA_V1)?;
            }
            if versao < 2 {
                tx.execute_batch(SCHEMA_V2)?;
            }
            tx.pragma_update(None, "user_version", VERSAO_ATUAL)?;
            tx.commit()?;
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

    /// Grava (ou substitui) a leitura SMART de um dispositivo no dia `day`.
    pub fn record_ssd(&self, dev: &SsdDevice, day: i64) -> Result<()> {
        let escreve = |v: Option<u64>| v.map(|x| x as i64);
        self.conn.execute(
            "INSERT OR REPLACE INTO ssd_health (device, day, percentage_used, data_written_bytes,
                 data_read_bytes, power_on_hours, media_errors, available_spare, temperature_c)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                dev.device,
                day,
                dev.percentage_used.map(i64::from),
                escreve(dev.data_written_bytes),
                escreve(dev.data_read_bytes),
                escreve(dev.power_on_hours),
                escreve(dev.media_errors),
                dev.available_spare.map(i64::from),
                dev.temperature_c.map(f64::from),
            ],
        )?;
        Ok(())
    }

    /// Pontos de SSD de `device` entre os dias `from_day` e `to_day` (inclusive), em ordem.
    pub fn ssd_trend(&self, device: &str, from_day: i64, to_day: i64) -> Result<Vec<SsdPoint>> {
        let mut st = self.conn.prepare(
            "SELECT day, percentage_used, data_written_bytes, power_on_hours, media_errors,
                    available_spare, temperature_c
             FROM ssd_health WHERE device = ?1 AND day >= ?2 AND day <= ?3 ORDER BY day",
        )?;
        let linhas = st.query_map(rusqlite::params![device, from_day, to_day], |r| {
            Ok(SsdPoint {
                day: r.get(0)?,
                percentage_used: r
                    .get::<_, Option<i64>>(1)?
                    .and_then(|v| u32::try_from(v).ok()),
                data_written_bytes: r
                    .get::<_, Option<i64>>(2)?
                    .and_then(|v| u64::try_from(v).ok()),
                power_on_hours: r
                    .get::<_, Option<i64>>(3)?
                    .and_then(|v| u64::try_from(v).ok()),
                media_errors: r
                    .get::<_, Option<i64>>(4)?
                    .and_then(|v| u64::try_from(v).ok()),
                available_spare: r
                    .get::<_, Option<i64>>(5)?
                    .and_then(|v| u32::try_from(v).ok()),
                temperature_c: r.get::<_, Option<f64>>(6)?.map(|t| t as f32),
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

/// Uma leitura diária de SSD, como vem do histórico.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SsdPoint {
    pub day: i64,
    pub percentage_used: Option<u32>,
    pub data_written_bytes: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub media_errors: Option<u64>,
    pub available_spare: Option<u32>,
    pub temperature_c: Option<f32>,
}

/// Estimativas a partir da tendência de um SSD.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SsdEstimate {
    /// Dias entre a primeira e a última leitura.
    pub span_days: i64,
    /// Média de gravação por dia, em GB (10^9 bytes).
    pub written_gb_per_day: Option<f64>,
    /// Desgaste por mês (pontos percentuais de `percentage_used`).
    pub wear_pct_per_month: Option<f64>,
    /// Vida útil total projetada, em meses (só com `percentage_used` > 0).
    pub lifetime_months_total: Option<f64>,
    /// Meses restantes projetados (só com `percentage_used` > 0).
    pub lifetime_months_left: Option<f64>,
}

/// Estima gravação diária, desgaste mensal e vida útil a partir de leituras diárias em ordem.
pub fn estimate_ssd(pontos: &[SsdPoint]) -> SsdEstimate {
    let (Some(primeiro), Some(ultimo)) = (pontos.first(), pontos.last()) else {
        return SsdEstimate::default();
    };
    let span = ultimo.day - primeiro.day;
    let mut out = SsdEstimate {
        span_days: span,
        ..SsdEstimate::default()
    };
    if span <= 0 {
        return out;
    }
    let dias = span as f64;
    out.written_gb_per_day = match (primeiro.data_written_bytes, ultimo.data_written_bytes) {
        (Some(a), Some(b)) if b >= a => Some((b - a) as f64 / 1e9 / dias),
        _ => None,
    };
    if let (Some(a), Some(b)) = (primeiro.percentage_used, ultimo.percentage_used) {
        let mes = (f64::from(b) - f64::from(a)) / dias * 30.0;
        if mes > 0.0 {
            out.wear_pct_per_month = Some(mes);
        }
        if let (true, Some(taxa)) = (b > 0, out.wear_pct_per_month) {
            out.lifetime_months_total = Some(100.0 / taxa);
            out.lifetime_months_left = Some((100.0 - f64::from(b)) / taxa);
        }
    }
    out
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

#[cfg(test)]
mod testes_ssd {
    use super::*;

    fn dev(pct: u32, escrito: u64) -> SsdDevice {
        SsdDevice {
            device: "/dev/nvme0".into(),
            protocol: "nvme".into(),
            percentage_used: Some(pct),
            data_written_bytes: Some(escrito),
            ..SsdDevice::default()
        }
    }

    /// Banco v1 montado à mão, com uma amostra, como o helper antigo deixava.
    fn banco_v1(path: &Path) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA_V1).unwrap();
        conn.execute("INSERT INTO samples VALUES (1000, 70.0, 9.5, NULL, 1)", [])
            .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }

    #[test]
    fn migracao_v1_para_v2_preserva_dados() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.sqlite");
        banco_v1(&path);
        let h = History::open(&path).unwrap();
        assert_eq!(h.schema_version().unwrap(), 2);
        assert_eq!(h.range(0, 2000).unwrap().len(), 1, "amostra v1 preservada");
        h.record_ssd(&dev(3, 1_000_000_000), 20_000).unwrap();
        assert_eq!(h.ssd_trend("/dev/nvme0", 0, 30_000).unwrap().len(), 1);
    }

    #[test]
    fn tendencia_e_registro_do_dia() {
        let h = History::open_in_memory().unwrap();
        h.record_ssd(&dev(3, 10), 100).unwrap();
        h.record_ssd(&dev(4, 20), 100).unwrap(); // substitui o dia
        h.record_ssd(&dev(5, 30), 101).unwrap();
        let t = h.ssd_trend("/dev/nvme0", 0, 200).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].percentage_used, Some(4));
        assert_eq!(t[1].data_written_bytes, Some(30));
        assert!(h.ssd_trend("/dev/outro", 0, 200).unwrap().is_empty());
    }

    #[test]
    fn estimativa_com_desgaste_projeta_vida() {
        let pontos = vec![
            SsdPoint {
                day: 0,
                percentage_used: Some(2),
                data_written_bytes: Some(0),
                power_on_hours: None,
                media_errors: None,
                available_spare: None,
                temperature_c: None,
            },
            SsdPoint {
                day: 300,
                percentage_used: Some(5),
                data_written_bytes: Some(30_000_000_000),
                power_on_hours: None,
                media_errors: None,
                available_spare: None,
                temperature_c: None,
            },
        ];
        let e = estimate_ssd(&pontos);
        assert_eq!(e.span_days, 300);
        assert!((e.written_gb_per_day.unwrap() - 0.1).abs() < 1e-9);
        // 3 pontos em 300 dias = 0,3 por mês; 100 / 0,3 meses de vida; (100 - 5) / 0,3 restantes.
        assert!((e.wear_pct_per_month.unwrap() - 0.3).abs() < 1e-9);
        assert!((e.lifetime_months_total.unwrap() - 100.0 / 0.3).abs() < 1e-6);
        assert!((e.lifetime_months_left.unwrap() - 95.0 / 0.3).abs() < 1e-6);
    }

    #[test]
    fn estimativa_sem_desgaste_nao_projeta() {
        let pontos = vec![
            SsdPoint {
                day: 0,
                percentage_used: Some(0),
                data_written_bytes: None,
                power_on_hours: None,
                media_errors: None,
                available_spare: None,
                temperature_c: None,
            },
            SsdPoint {
                day: 10,
                percentage_used: Some(0),
                data_written_bytes: None,
                power_on_hours: None,
                media_errors: None,
                available_spare: None,
                temperature_c: None,
            },
        ];
        let e = estimate_ssd(&pontos);
        assert!(e.lifetime_months_total.is_none() && e.wear_pct_per_month.is_none());
        assert_eq!(estimate_ssd(&[]), SsdEstimate::default());
    }
}
