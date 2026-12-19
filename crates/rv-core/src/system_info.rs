//! Informações estáticas da máquina: DMI, CPU, memória, kernel, SO e discos.
//! Campos que exigem root (ex.: `product_serial`) ficam vazios sem erro.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::sysfs::SysfsRoot;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemInfo {
    pub vendor: String,
    pub product_name: String,    // "83GM"
    pub product_version: String, // "Yoga Slim 7 14IMH9"
    pub serial: String,          // product_serial (pode exigir root → vazio)
    pub bios_vendor: String,
    pub bios_version: String,
    pub bios_date: String,
    pub cpu_model: String,
    pub cpu_cores: u32,
    pub memory_total_mb: u64,
    pub kernel: String,
    pub os_pretty_name: String,
    pub hostname: String,
    pub disks: Vec<DiskInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskInfo {
    pub name: String,
    pub model: String,
    pub size_gb: f32,
}

/// Lê todas as informações estáticas. Nunca falha: o que não existir fica vazio/zero.
pub fn read(root: &SysfsRoot) -> SystemInfo {
    let dmi = |campo: &str| {
        root.read_string(format!("/sys/class/dmi/id/{campo}"))
            .unwrap_or_default()
    };
    let cpuinfo = root.read_string("/proc/cpuinfo").unwrap_or_default();
    let (cpu_model, cpu_cores) = parse_cpuinfo(&cpuinfo);

    SystemInfo {
        vendor: dmi("sys_vendor"),
        product_name: dmi("product_name"),
        product_version: dmi("product_version"),
        serial: dmi("product_serial"),
        bios_vendor: dmi("bios_vendor"),
        bios_version: dmi("bios_version"),
        bios_date: dmi("bios_date"),
        cpu_model,
        cpu_cores,
        memory_total_mb: root
            .read_string("/proc/meminfo")
            .and_then(|m| parse_mem_total_kb(&m))
            .map(|kb| kb / 1024)
            .unwrap_or(0),
        kernel: root
            .read_string("/proc/sys/kernel/osrelease")
            .unwrap_or_default(),
        os_pretty_name: root
            .read_string("/etc/os-release")
            .and_then(|t| campo_os_release(&t, "PRETTY_NAME"))
            .unwrap_or_default(),
        hostname: root
            .read_string("/proc/sys/kernel/hostname")
            .unwrap_or_default(),
        disks: read_disks(root),
    }
}

/// (modelo, núcleos físicos). Núcleos = pares distintos (physical id, core id);
/// sem essas linhas, cai para a contagem de processadores lógicos.
fn parse_cpuinfo(texto: &str) -> (String, u32) {
    let mut modelo = String::new();
    let mut nucleos: HashSet<(String, String)> = HashSet::new();
    let mut logicos = 0u32;
    let (mut fisico, mut nucleo) = (None::<String>, None::<String>);
    for linha in texto.lines().chain(std::iter::once("")) {
        if linha.trim().is_empty() {
            if let (Some(f), Some(c)) = (fisico.take(), nucleo.take()) {
                nucleos.insert((f, c));
            }
            fisico = None;
            nucleo = None;
            continue;
        }
        let Some((chave, valor)) = linha.split_once(':') else {
            continue;
        };
        let (chave, valor) = (chave.trim(), valor.trim());
        match chave {
            "processor" => logicos += 1,
            "model name" if modelo.is_empty() => modelo = valor.to_owned(),
            "physical id" => fisico = Some(valor.to_owned()),
            "core id" => nucleo = Some(valor.to_owned()),
            _ => {}
        }
    }
    let cores = if nucleos.is_empty() {
        logicos
    } else {
        nucleos.len() as u32
    };
    (modelo, cores)
}

fn parse_mem_total_kb(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

fn campo_os_release(texto: &str, chave: &str) -> Option<String> {
    texto.lines().find_map(|l| {
        let valor = l.strip_prefix(chave)?.strip_prefix('=')?;
        Some(valor.trim().trim_matches('"').to_owned())
    })
}

/// Discos `nvme*` e `sd*` de `/sys/block`. Tamanho em GB decimais (setor = 512 B).
fn read_disks(root: &SysfsRoot) -> Vec<DiskInfo> {
    root.list_dir("/sys/block")
        .into_iter()
        .filter(|n| n.starts_with("nvme") || n.starts_with("sd"))
        .map(|name| {
            let base = format!("/sys/block/{name}");
            let setores = root.read_u64(format!("{base}/size")).unwrap_or(0);
            DiskInfo {
                model: root
                    .read_string(format!("{base}/device/model"))
                    .unwrap_or_default(),
                size_gb: (setores * 512) as f32 / 1e9,
                name,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::test_support::Fake;

    #[test]
    fn cpuinfo_conta_nucleos_fisicos() {
        let texto = "processor\t: 0\nmodel name\t: Intel Core Ultra\nphysical id\t: 0\ncore id\t: 0\n\n\
                     processor\t: 1\nmodel name\t: Intel Core Ultra\nphysical id\t: 0\ncore id\t: 0\n\n\
                     processor\t: 2\nphysical id\t: 0\ncore id\t: 1\n";
        let (modelo, nucleos) = parse_cpuinfo(texto);
        assert_eq!(modelo, "Intel Core Ultra");
        assert_eq!(nucleos, 2);
        assert_eq!(parse_cpuinfo("processor : 0\nprocessor : 1\n").1, 2);
    }

    #[test]
    fn sistema_e_discos() {
        let f = Fake::new();
        f.file("/sys/class/dmi/id/product_name", "83GM\n")
            .file("/sys/class/dmi/id/sys_vendor", "LENOVO\n")
            .file("/proc/meminfo", "MemTotal:       16000000 kB\n")
            .file(
                "/etc/os-release",
                "NAME=NixOS\nPRETTY_NAME=\"NixOS 26.05\"\n",
            )
            .file("/sys/block/nvme0n1/size", "1000215216\n")
            .file("/sys/block/nvme0n1/device/model", "SSD X\n")
            .file("/sys/block/loop0/size", "0\n");
        let info = read(&f.root);
        assert_eq!(info.product_name, "83GM");
        assert_eq!(info.vendor, "LENOVO");
        assert_eq!(info.serial, "");
        assert_eq!(info.memory_total_mb, 15625);
        assert_eq!(info.os_pretty_name, "NixOS 26.05");
        assert_eq!(info.disks.len(), 1);
        assert_eq!(info.disks[0].model, "SSD X");
        assert!((info.disks[0].size_gb - 512.1).abs() < 0.1);
    }
}
