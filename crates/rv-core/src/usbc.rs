//! Carregador: tomada, porta USB-C e carga da bateria.
//!
//! Fontes confiáveis (testadas no Yoga Slim 7 14IMH9, kernel 7.3):
//! - `power_supply` do tipo `Mains` com `online` (tomada). É a fonte de "conectado".
//! - `/sys/class/typec/portN`: `power_role` (`[sink]` = recebendo energia),
//!   `power_operation_mode` (`default` | `1.5A` | `3.0A` | `usb_power_delivery`),
//!   `usb_power_delivery_revision`, e a existência de `portN-partner` (algo conectado).
//! - `BAT*/status` e `power_now` (potência real entrando na bateria quando `Charging`).
//!
//! Os atributos `ucsi-source-psy-*` (tensão e corrente) vêm zerados neste firmware. Por isso
//! só são usados quando reportam valor maior que zero, e nunca como fonte de "conectado".
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::battery::{self, BatteryInfo, ChargeStatus};
use crate::sysfs::{SysfsRoot, parse_bracketed};

const POWER_SUPPLY: &str = "/sys/class/power_supply";
const TYPEC: &str = "/sys/class/typec";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsbcPort {
    pub name: String,
    pub online: bool,
    pub voltage_v: f32,
    pub current_max_a: f32,
    /// voltage * current_max (W negociados).
    pub power_w: f32,
    pub usb_type: String,
}

/// Modo de energia anunciado pela porta USB-C (`power_operation_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChargerMode {
    /// Negociação USB Power Delivery.
    UsbPd,
    /// Corrente de 3,0 A anunciada pelo carregador (sem PD).
    Usb3A,
    /// Corrente de 1,5 A anunciada pelo carregador (sem PD): carregamento fraco.
    Usb15A,
    /// Modo USB padrão (sem anúncio de corrente): carregamento fraco.
    UsbDefault,
    /// Porta sem informação de modo.
    Unknown,
}

/// Resumo do carregador para a GUI e a CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChargerSummary {
    /// Tomada conectada (`Mains` online).
    pub connected: bool,
    /// Porta que fornece energia (`sink` com algo conectado), numerada a partir de 1: "USB-C 1".
    pub port: Option<String>,
    pub mode: ChargerMode,
    /// Revisão do USB PD publicada pela porta (ex.: "3.0").
    pub pd_revision: Option<String>,
    /// Potência negociada (W), só quando o UCSI reporta valor maior que zero.
    pub negotiated_w: Option<f32>,
    /// Potência entrando na bateria (W), só quando a bateria está `Charging`.
    pub charging_power_w: Option<f32>,
    pub battery_status: ChargeStatus,
    /// Potência da bateria (W, magnitude de `power_now`). Em descarga, é o consumo do sistema.
    pub battery_power_w: f32,
    /// Conservação ativa (`charge_types` = `Long_Life` ou `conservation_mode` = 1).
    pub conservation: bool,
    pub verdict: ChargerVerdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChargerVerdict {
    /// Nenhuma porta USB-C está fornecendo energia.
    None,
    /// Carregador conectado, mas abaixo do limiar.
    Weak,
    /// Carregador conectado com potência acima do limiar.
    Ok,
    /// Porta online sem dados de tensão/corrente (comum: o UCSI deste firmware reporta 0 V e 0 A).
    Unknown,
}

/// Portas USB-C com fonte de energia (UCSI). Vazio se o kernel não expuser UCSI.
pub fn read(root: &SysfsRoot) -> Vec<UsbcPort> {
    root.dirs_matching(POWER_SUPPLY, "ucsi-source-psy-", "")
        .into_iter()
        .map(|dir| {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let voltage_v = root.read_f32(dir.join("voltage_now")).unwrap_or(0.0) / 1e6;
            let current_max_a = root.read_f32(dir.join("current_max")).unwrap_or(0.0) / 1e6;
            let usb_type = root
                .read_string(dir.join("usb_type"))
                .map(|t| {
                    let (_, ativo) = parse_bracketed(&t);
                    ativo.unwrap_or(t)
                })
                .unwrap_or_default();
            UsbcPort {
                online: root.read_u64(dir.join("online")) == Some(1),
                power_w: voltage_v * current_max_a,
                voltage_v,
                current_max_a,
                usb_type,
                name,
            }
        })
        .collect()
}

/// Porta Type-C com o número (`portN` → `N`) e o diretório, ordenadas pelo número.
fn portas_typec(root: &SysfsRoot) -> Vec<(u32, std::path::PathBuf)> {
    let mut portas: Vec<(u32, std::path::PathBuf)> = root
        .list_dir(TYPEC)
        .into_iter()
        .filter_map(|nome| {
            let n = nome.strip_prefix("port")?.parse::<u32>().ok()?;
            let dir = Path::new(TYPEC).join(&nome);
            root.path(&dir).is_dir().then_some((n, dir))
        })
        .collect();
    portas.sort_by_key(|(n, _)| *n);
    portas
}

/// Valor ativo de um atributo: a opção entre colchetes, ou o próprio texto quando é uma só opção.
fn valor_ativo(texto: &str) -> Option<String> {
    let (opcoes, ativa) = parse_bracketed(texto);
    ativa.or_else(|| (opcoes.len() == 1).then(|| opcoes[0].clone()))
}

fn modo_de(texto: &str) -> ChargerMode {
    match texto {
        "usb_power_delivery" => ChargerMode::UsbPd,
        "3.0A" => ChargerMode::Usb3A,
        "1.5A" => ChargerMode::Usb15A,
        "default" => ChargerMode::UsbDefault,
        _ => ChargerMode::Unknown,
    }
}

/// Monta o resumo do carregador a partir da tomada, das portas Type-C, do UCSI e da bateria.
///
/// Veredito: sem tomada, `None`. Com UCSI > 0, pela potência negociada (`weak_below_w`).
/// Com PD ou 3,0 A, `Ok`. Com 1,5 A ou modo padrão, `Weak`. Sem modo, `Weak` só se a bateria
/// estiver carregando abaixo do limiar, senão `Unknown`. Potência de carga baixa com PD ou
/// 3,0 A não gera `Weak`, porque o carregamento desacelera perto de cheio.
pub fn summarize(
    root: &SysfsRoot,
    bateria: Option<&BatteryInfo>,
    usbc: &[UsbcPort],
    weak_below_w: f32,
) -> ChargerSummary {
    let connected = battery::ac_online(root);

    let porta = portas_typec(root).into_iter().find(|(n, dir)| {
        let sink = root
            .read_string(dir.join("power_role"))
            .and_then(|t| valor_ativo(&t))
            .as_deref()
            == Some("sink");
        sink && root.exists(Path::new(TYPEC).join(format!("port{n}-partner")))
    });
    let (port, mode, pd_revision) = match porta {
        Some((n, dir)) => (
            Some(format!("USB-C {}", n + 1)),
            root.read_string(dir.join("power_operation_mode"))
                .and_then(|t| valor_ativo(&t))
                .map_or(ChargerMode::Unknown, |m| modo_de(&m)),
            root.read_string(dir.join("usb_power_delivery_revision"))
                .filter(|r| !r.is_empty()),
        ),
        None => (None, ChargerMode::Unknown, None),
    };

    let negotiated_w = usbc
        .iter()
        .filter(|p| p.online && p.power_w > 0.0)
        .map(|p| p.power_w)
        .reduce(f32::max);

    let battery_status = bateria.map_or(ChargeStatus::Unknown, |b| b.status);
    let battery_power_w = bateria.map_or(0.0, |b| b.power_w);
    let charging_power_w = (battery_status == ChargeStatus::Charging && battery_power_w > 0.0)
        .then_some(battery_power_w);
    let conservation = bateria.is_some_and(|b| {
        b.charge_type.as_deref() == Some("Long_Life") || b.conservation_mode == Some(true)
    });

    let verdict = if !connected {
        ChargerVerdict::None
    } else if let Some(w) = negotiated_w {
        if w < weak_below_w {
            ChargerVerdict::Weak
        } else {
            ChargerVerdict::Ok
        }
    } else {
        match mode {
            ChargerMode::UsbPd | ChargerMode::Usb3A => ChargerVerdict::Ok,
            ChargerMode::Usb15A | ChargerMode::UsbDefault => ChargerVerdict::Weak,
            ChargerMode::Unknown => match charging_power_w {
                Some(w) if w < weak_below_w => ChargerVerdict::Weak,
                _ => ChargerVerdict::Unknown,
            },
        }
    };

    ChargerSummary {
        connected,
        port,
        mode,
        pd_revision,
        negotiated_w,
        charging_power_w,
        battery_status,
        battery_power_w,
        conservation,
        verdict,
    }
}

/// Avalia o carregador pela porta online de maior potência informada:
/// `None` sem porta online; `Unknown` se as portas online não informam potência (> 0 W);
/// `Weak` se abaixo de `weak_below_w`; senão `Ok`.
pub fn verdict(ports: &[UsbcPort], weak_below_w: f32) -> ChargerVerdict {
    if !ports.iter().any(|p| p.online) {
        return ChargerVerdict::None;
    }
    let melhor = ports
        .iter()
        .filter(|p| p.online && p.power_w > 0.0)
        .map(|p| p.power_w)
        .reduce(f32::max);
    match melhor {
        None => ChargerVerdict::Unknown,
        Some(w) if w < weak_below_w => ChargerVerdict::Weak,
        Some(_) => ChargerVerdict::Ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn le_porta_e_avalia() {
        let f = Fake::new();
        let p = "/sys/class/power_supply/ucsi-source-psy-USBC000:001";
        f.file(&format!("{p}/online"), "1\n")
            .file(&format!("{p}/voltage_now"), "20000000\n")
            .file(&format!("{p}/current_max"), "3000000\n")
            .file(&format!("{p}/usb_type"), "PD [PD_PPS] Unknown\n");
        let portas = read(&f.root);
        assert_eq!(portas.len(), 1);
        assert!((portas[0].power_w - 60.0).abs() < 1e-3);
        assert_eq!(portas[0].usb_type, "PD_PPS");
        assert_eq!(verdict(&portas, 45.0), ChargerVerdict::Ok);
        assert_eq!(verdict(&portas, 90.0), ChargerVerdict::Weak);
    }

    #[test]
    fn sem_porta_online() {
        let f = Fake::new();
        f.file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:002/online",
            "0\n",
        );
        let portas = read(&f.root);
        assert_eq!(verdict(&portas, 45.0), ChargerVerdict::None);
        assert_eq!(verdict(&[], 45.0), ChargerVerdict::None);
    }

    #[test]
    fn online_sem_dados_e_unknown() {
        let f = Fake::new();
        // Mesmo caso do firmware real: online=1 mas tensão e corrente 0.
        f.file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:001/online",
            "1\n",
        )
        .file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:001/voltage_now",
            "0\n",
        )
        .file(
            "/sys/class/power_supply/ucsi-source-psy-USBC000:001/current_max",
            "0\n",
        );
        assert_eq!(verdict(&read(&f.root), 45.0), ChargerVerdict::Unknown);
    }

    const PS: &str = "/sys/class/power_supply";
    const TC: &str = "/sys/class/typec";

    /// Tomada (ADP1) online ou não.
    fn tomada(f: &Fake, online: bool) {
        f.file(&format!("{PS}/ADP1/type"), "Mains\n").file(
            &format!("{PS}/ADP1/online"),
            if online { "1\n" } else { "0\n" },
        );
    }

    /// Bateria BAT0 com status, potência (µW) e modo `charge_types`.
    fn bateria(f: &Fake, status: &str, power_uw: u64, charge_types: &str) {
        f.file(&format!("{PS}/BAT0/type"), "Battery\n")
            .file(&format!("{PS}/BAT0/status"), &format!("{status}\n"))
            .file(&format!("{PS}/BAT0/power_now"), &format!("{power_uw}\n"))
            .file(&format!("{PS}/BAT0/capacity"), "70\n")
            .file(
                &format!("{PS}/BAT0/charge_types"),
                &format!("{charge_types}\n"),
            );
    }

    /// Porta `portN` com papel, modo e (opcional) parceiro conectado.
    fn porta(f: &Fake, n: u32, papel: &str, modo: &str, parceiro: bool, pd: Option<&str>) {
        let dir = format!("{TC}/port{n}");
        f.file(&format!("{dir}/power_role"), &format!("{papel}\n"))
            .file(&format!("{dir}/power_operation_mode"), &format!("{modo}\n"));
        if let Some(rev) = pd {
            f.file(
                &format!("{dir}/usb_power_delivery_revision"),
                &format!("{rev}\n"),
            );
        }
        if parceiro {
            f.file(&format!("{TC}/port{n}-partner/type"), "device\n");
        }
    }

    fn resumo(f: &Fake, limiar: f32) -> ChargerSummary {
        let bat = battery::read(&f.root).unwrap();
        summarize(&f.root, bat.as_ref(), &read(&f.root), limiar)
    }

    #[test]
    fn na_tomada_com_pd_carregando() {
        let f = Fake::new();
        tomada(&f, true);
        porta(
            &f,
            0,
            "source [sink]",
            "usb_power_delivery",
            true,
            Some("3.0"),
        );
        bateria(&f, "Charging", 23_400_000, "Fast Standard [Long_Life]");
        let r = resumo(&f, 45.0);
        assert!(r.connected);
        assert_eq!(r.port.as_deref(), Some("USB-C 1"));
        assert_eq!(r.mode, ChargerMode::UsbPd);
        assert_eq!(r.pd_revision.as_deref(), Some("3.0"));
        assert_eq!(r.negotiated_w, None);
        assert!((r.charging_power_w.unwrap() - 23.4).abs() < 1e-3);
        assert_eq!(r.battery_status, ChargeStatus::Charging);
        assert_eq!(r.verdict, ChargerVerdict::Ok);
    }

    #[test]
    fn na_tomada_sem_carregar_em_conservacao() {
        let f = Fake::new();
        tomada(&f, true);
        porta(
            &f,
            0,
            "source [sink]",
            "usb_power_delivery",
            true,
            Some("3.0"),
        );
        bateria(&f, "Not charging", 0, "Fast Standard [Long_Life]");
        let r = resumo(&f, 45.0);
        assert!(r.connected);
        assert_eq!(r.charging_power_w, None);
        assert!(r.conservation);
        assert_eq!(r.battery_status, ChargeStatus::NotCharging);
        assert_eq!(r.verdict, ChargerVerdict::Ok);
    }

    #[test]
    fn fora_da_tomada_consome_da_bateria() {
        let f = Fake::new();
        tomada(&f, false);
        bateria(&f, "Discharging", 6_500_000, "Fast Standard [Standard]");
        let r = resumo(&f, 45.0);
        assert!(!r.connected);
        assert_eq!(r.port, None);
        assert_eq!(r.charging_power_w, None);
        assert!((r.battery_power_w - 6.5).abs() < 1e-3);
        assert!(!r.conservation);
        assert_eq!(r.verdict, ChargerVerdict::None);
    }

    #[test]
    fn porta_1_5a_e_fraca() {
        let f = Fake::new();
        tomada(&f, true);
        porta(&f, 0, "source [sink]", "1.5A", true, None);
        bateria(&f, "Charging", 10_000_000, "Fast Standard [Standard]");
        let r = resumo(&f, 45.0);
        assert_eq!(r.mode, ChargerMode::Usb15A);
        assert_eq!(r.pd_revision, None);
        assert_eq!(r.verdict, ChargerVerdict::Weak);
    }

    #[test]
    fn modo_padrao_e_fraco() {
        let f = Fake::new();
        tomada(&f, true);
        porta(&f, 1, "[sink] source", "default", true, None);
        let r = resumo(&f, 45.0);
        assert_eq!(r.port.as_deref(), Some("USB-C 2"));
        assert_eq!(r.mode, ChargerMode::UsbDefault);
        assert_eq!(r.verdict, ChargerVerdict::Weak);
    }

    #[test]
    fn porta_source_ou_sem_parceiro_nao_conta() {
        let f = Fake::new();
        tomada(&f, true);
        porta(&f, 0, "[source] sink", "usb_power_delivery", true, None);
        porta(&f, 1, "source [sink]", "usb_power_delivery", false, None);
        let r = resumo(&f, 45.0);
        assert_eq!(r.port, None);
        assert_eq!(r.mode, ChargerMode::Unknown);
        assert_eq!(r.verdict, ChargerVerdict::Unknown);
    }

    #[test]
    fn sem_modo_nao_vira_fraco_sem_carga_observada() {
        let f = Fake::new();
        tomada(&f, true);
        bateria(&f, "Not charging", 0, "Fast Standard [Long_Life]");
        let r = resumo(&f, 45.0);
        assert!(r.connected);
        assert_eq!(r.verdict, ChargerVerdict::Unknown);
    }

    #[test]
    fn sem_modo_com_carga_baixa_e_fraco() {
        let f = Fake::new();
        tomada(&f, true);
        bateria(&f, "Charging", 12_000_000, "Fast Standard [Standard]");
        let r = resumo(&f, 45.0);
        assert_eq!(r.verdict, ChargerVerdict::Weak);
    }

    #[test]
    fn ucsi_zerado_nao_e_potencia() {
        let f = Fake::new();
        tomada(&f, true);
        porta(
            &f,
            0,
            "source [sink]",
            "usb_power_delivery",
            true,
            Some("3.0"),
        );
        let p = "/sys/class/power_supply/ucsi-source-psy-USBC000:001";
        f.file(&format!("{p}/online"), "1\n")
            .file(&format!("{p}/voltage_now"), "0\n")
            .file(&format!("{p}/current_max"), "0\n");
        let r = resumo(&f, 45.0);
        assert_eq!(r.negotiated_w, None);
        assert_eq!(r.verdict, ChargerVerdict::Ok);
    }

    #[test]
    fn ucsi_com_valor_define_o_veredito() {
        let f = Fake::new();
        tomada(&f, true);
        porta(&f, 0, "source [sink]", "default", true, None);
        let p = "/sys/class/power_supply/ucsi-source-psy-USBC000:001";
        f.file(&format!("{p}/online"), "1\n")
            .file(&format!("{p}/voltage_now"), "20000000\n")
            .file(&format!("{p}/current_max"), "3000000\n");
        let r = resumo(&f, 45.0);
        assert!((r.negotiated_w.unwrap() - 60.0).abs() < 1e-3);
        assert_eq!(r.verdict, ChargerVerdict::Ok);
        assert_eq!(resumo(&f, 90.0).verdict, ChargerVerdict::Weak);
    }
}
