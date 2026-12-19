//! Tipos do Hardware Scan (diagnóstico). Compartilhados pelo helper, pelo rv-core e pela UI.
//!
//! O resultado trafega como JSON no D-Bus (`DiagnosticFinished`, `LastDiagnostics`):
//! `{ "kind", "status", "started", "finished", "summary", "details": [{label, value, status}] }`.

use serde::{Deserialize, Serialize};

/// Tipos de teste. `Full` roda todos em sequência (no rv-core).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    Memory,
    Disk,
    Battery,
    Cpu,
    Thermal,
    Wireless,
    Firmware,
    Full,
}

impl DiagnosticKind {
    /// Todos os tipos individuais (sem `Full`).
    pub const SINGLE: &'static [DiagnosticKind] = &[
        DiagnosticKind::Battery,
        DiagnosticKind::Thermal,
        DiagnosticKind::Wireless,
        DiagnosticKind::Firmware,
        DiagnosticKind::Cpu,
        DiagnosticKind::Memory,
        DiagnosticKind::Disk,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            DiagnosticKind::Memory => "memory",
            DiagnosticKind::Disk => "disk",
            DiagnosticKind::Battery => "battery",
            DiagnosticKind::Cpu => "cpu",
            DiagnosticKind::Thermal => "thermal",
            DiagnosticKind::Wireless => "wireless",
            DiagnosticKind::Firmware => "firmware",
            DiagnosticKind::Full => "full",
        }
    }

    /// `true` para os testes que só o helper (root) executa.
    pub const fn runs_in_helper(self) -> bool {
        matches!(self, DiagnosticKind::Memory | DiagnosticKind::Disk)
    }
}

impl std::fmt::Display for DiagnosticKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for DiagnosticKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        [DiagnosticKind::Full]
            .iter()
            .chain(DiagnosticKind::SINGLE)
            .copied()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| format!("tipo de diagnóstico desconhecido: {s}"))
    }
}

/// Situação de um teste ou de uma linha de detalhe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagStatus {
    Skipped,
    Pass,
    Cancelled,
    Warning,
    Fail,
}

impl DiagStatus {
    /// Pior status entre dois: falha > aviso > cancelado > ok > ignorado.
    pub fn worst(self, outro: DiagStatus) -> DiagStatus {
        self.max(outro)
    }

    /// Pior status de uma lista. Vazia vira `Skipped`.
    pub fn worst_of<I: IntoIterator<Item = DiagStatus>>(itens: I) -> DiagStatus {
        itens
            .into_iter()
            .reduce(DiagStatus::worst)
            .unwrap_or(DiagStatus::Skipped)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticDetail {
    pub label: String,
    pub value: String,
    pub status: DiagStatus,
}

impl DiagnosticDetail {
    pub fn new(label: impl Into<String>, value: impl Into<String>, status: DiagStatus) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            status,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticResult {
    pub kind: DiagnosticKind,
    pub status: DiagStatus,
    /// Instantes UNIX (s).
    pub started: u64,
    pub finished: u64,
    pub summary: String,
    pub details: Vec<DiagnosticDetail>,
}

impl DiagnosticResult {
    /// Monta o resultado e deriva o status geral dos detalhes.
    pub fn new(
        kind: DiagnosticKind,
        started: u64,
        finished: u64,
        summary: impl Into<String>,
        details: Vec<DiagnosticDetail>,
    ) -> Self {
        let status = DiagStatus::worst_of(details.iter().map(|d| d.status));
        Self {
            kind,
            status,
            started,
            finished,
            summary: summary.into(),
            details,
        }
    }

    /// Resultado de cancelamento.
    pub fn cancelled(kind: DiagnosticKind, started: u64, finished: u64) -> Self {
        Self {
            kind,
            status: DiagStatus::Cancelled,
            started,
            finished,
            summary: "Cancelado pelo usuário.".into(),
            details: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_no_formato_do_contrato() {
        let r = DiagnosticResult::new(
            DiagnosticKind::Battery,
            10,
            20,
            "Bateria saudável.",
            vec![
                DiagnosticDetail::new("Saúde", "91 %", DiagStatus::Pass),
                DiagnosticDetail::new("Ciclos", "120", DiagStatus::Pass),
            ],
        );
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["kind"], "battery");
        assert_eq!(json["status"], "pass");
        assert_eq!(json["details"][0]["status"], "pass");
        let volta: DiagnosticResult = serde_json::from_value(json).unwrap();
        assert_eq!(volta, r);
    }

    #[test]
    fn pior_status_vence() {
        assert_eq!(
            DiagStatus::worst_of([DiagStatus::Pass, DiagStatus::Warning, DiagStatus::Skipped]),
            DiagStatus::Warning
        );
        assert_eq!(DiagStatus::worst_of([]), DiagStatus::Skipped);
        assert_eq!(
            DiagStatus::worst_of([DiagStatus::Skipped, DiagStatus::Pass]),
            DiagStatus::Pass
        );
    }

    #[test]
    fn tipos_por_nome() {
        assert_eq!("disk".parse::<DiagnosticKind>(), Ok(DiagnosticKind::Disk));
        assert_eq!("full".parse::<DiagnosticKind>(), Ok(DiagnosticKind::Full));
        assert!("nada".parse::<DiagnosticKind>().is_err());
    }
}
