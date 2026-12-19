//! Perfis de energia: power-profiles-daemon (D-Bus de sistema, sem root) com
//! fallback de leitura em `platform_profile`.
use std::collections::HashMap;

use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use zbus::OwnedVariant;

use crate::sysfs::SysfsRoot;
use crate::{Error, Result};

pub const PPD_NAME: &str = "org.freedesktop.UPower.PowerProfiles";
pub const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
pub const PPD_IFACE: &str = "org.freedesktop.UPower.PowerProfiles";
/// Nome legado do power-profiles-daemon (ainda exportado por versões antigas).
pub const PPD_LEGACY_NAME: &str = "net.hadess.PowerProfiles";
pub const PPD_LEGACY_PATH: &str = "/net/hadess/PowerProfiles";
pub const PPD_LEGACY_IFACE: &str = "net.hadess.PowerProfiles";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PowerProfile {
    PowerSaver,
    Balanced,
    Performance,
}

impl PowerProfile {
    /// Nome usado pelo PPD ("power-saver" | "balanced" | "performance").
    pub const fn ppd_name(self) -> &'static str {
        match self {
            Self::PowerSaver => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    /// Converte o nome do PPD (ou de `platform_profile`, que usa "low-power") de volta.
    pub fn from_ppd_name(nome: &str) -> Option<Self> {
        match nome {
            "power-saver" | "low-power" => Some(Self::PowerSaver),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CpuTuning {
    pub epp: Option<String>,
    pub epp_available: Vec<String>,
    pub no_turbo: Option<bool>,
    pub max_perf_pct: Option<u8>,
    pub governor: Option<String>,
}

/// Cliente do power-profiles-daemon. Tenta o nome atual e, na falta, o legado.
#[derive(Debug, Clone)]
pub struct PowerProfiles {
    proxy: zbus::Proxy<'static>,
}

impl PowerProfiles {
    /// Conecta ao PPD no barramento informado. Erro se nenhum dos dois nomes responder.
    pub async fn connect(conn: &zbus::Connection) -> Result<Self> {
        let candidatos = [
            (PPD_NAME, PPD_PATH, PPD_IFACE),
            (PPD_LEGACY_NAME, PPD_LEGACY_PATH, PPD_LEGACY_IFACE),
        ];
        let mut ultimo_erro = None;
        for (nome, caminho, iface) in candidatos {
            let proxy = zbus::Proxy::new(conn, nome, caminho, iface).await?;
            match proxy.get_property::<String>("ActiveProfile").await {
                Ok(_) => return Ok(Self { proxy }),
                Err(e) => ultimo_erro = Some(e),
            }
        }
        Err(ultimo_erro
            .map(Error::from)
            .unwrap_or(Error::Unsupported("power-profiles-daemon")))
    }

    /// Perfil ativo agora.
    pub async fn active(&self) -> Result<PowerProfile> {
        let nome: String = self.proxy.get_property("ActiveProfile").await?;
        PowerProfile::from_ppd_name(&nome).ok_or_else(|| Error::Parse {
            path: std::path::PathBuf::from("ActiveProfile (PPD)"),
            value: nome,
        })
    }

    /// Troca o perfil ativo (sem root; o PPD decide e pode recusar com erro D-Bus).
    pub async fn set_active(&self, perfil: PowerProfile) -> Result<()> {
        self.proxy
            .set_property("ActiveProfile", perfil.ppd_name())
            .await
            .map_err(zbus::Error::from)?;
        Ok(())
    }

    /// Perfis que o PPD oferece nesta máquina (propriedade `Profiles`).
    pub async fn profiles(&self) -> Result<Vec<PowerProfile>> {
        let itens: Vec<HashMap<String, OwnedVariant>> = self.proxy.get_property("Profiles").await?;
        let mut out = Vec::new();
        for item in itens {
            let perfil = item
                .get("Profile")
                .and_then(|v| String::try_from(v.clone()).ok())
                .and_then(|nome| PowerProfile::from_ppd_name(&nome));
            out.extend(perfil);
        }
        Ok(out)
    }

    /// Fluxo de mudanças do `ActiveProfile` (emitido quando o perfil muda por qualquer motivo).
    pub async fn watch_active(&self) -> Result<impl Stream<Item = PowerProfile> + use<>> {
        let stream = self
            .proxy
            .receive_property_changed::<String>("ActiveProfile")
            .await;
        Ok(stream.filter_map(|mudanca| async move {
            let nome = mudanca.get().await.ok()?;
            PowerProfile::from_ppd_name(&nome)
        }))
    }
}

/// Perfil de `platform_profile` (ACPI), usado quando não há PPD: "low-power" | "balanced" | "performance".
pub fn read_platform_profile(root: &SysfsRoot) -> Option<String> {
    root.read_string("/sys/firmware/acpi/platform_profile")
}

/// Ajuste fino de CPU. Leitura via `cpufreq/policy0` (todas as políticas costumam coincidir).
pub fn read_cpu_tuning(root: &SysfsRoot) -> CpuTuning {
    const POLICY: &str = "/sys/devices/system/cpu/cpufreq/policy0";
    let pstate = "/sys/devices/system/cpu/intel_pstate";
    CpuTuning {
        epp: root.read_string(format!("{POLICY}/energy_performance_preference")),
        epp_available: root
            .read_string(format!("{POLICY}/energy_performance_available_preferences"))
            .map(|t| t.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default(),
        no_turbo: root.read_u64(format!("{pstate}/no_turbo")).map(|v| v == 1),
        max_perf_pct: root
            .read_u64(format!("{pstate}/max_perf_pct"))
            .and_then(|v| u8::try_from(v).ok()),
        governor: root.read_string(format!("{POLICY}/scaling_governor")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn nomes_do_ppd() {
        assert_eq!(
            PowerProfile::from_ppd_name("power-saver"),
            Some(PowerProfile::PowerSaver)
        );
        assert_eq!(
            PowerProfile::from_ppd_name("low-power"),
            Some(PowerProfile::PowerSaver)
        );
        assert_eq!(PowerProfile::from_ppd_name("xyz"), None);
        assert_eq!(PowerProfile::Balanced.ppd_name(), "balanced");
    }

    #[test]
    fn cpu_e_plataforma() {
        let f = Fake::new();
        f.file(
            "/sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference",
            "balance_performance\n",
        )
        .file(
            "/sys/devices/system/cpu/cpufreq/policy0/energy_performance_available_preferences",
            "default performance balance_performance balance_power power\n",
        )
        .file(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor",
            "powersave\n",
        )
        .file("/sys/devices/system/cpu/intel_pstate/no_turbo", "0\n")
        .file("/sys/devices/system/cpu/intel_pstate/max_perf_pct", "100\n")
        .file("/sys/firmware/acpi/platform_profile", "balanced\n");
        let t = read_cpu_tuning(&f.root);
        assert_eq!(t.epp.as_deref(), Some("balance_performance"));
        assert_eq!(t.epp_available.len(), 5);
        assert_eq!(t.no_turbo, Some(false));
        assert_eq!(t.max_perf_pct, Some(100));
        assert_eq!(t.governor.as_deref(), Some("powersave"));
        assert_eq!(read_platform_profile(&f.root).as_deref(), Some("balanced"));
    }
}
