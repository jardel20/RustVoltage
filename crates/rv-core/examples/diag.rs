//! Roda os testes do Hardware Scan que não precisam de root e imprime o resultado em JSON.
//! Não toca em sysfs nem no disco além de gravar o resultado em `diagnostics.json` no
//! diretório de dados do usuário. O estresse de CPU e os testes do helper ficam de fora.
//!
//! Uso: `cargo run -p rv-core --example diag -- [bateria|termicos|sem-fio|firmware|todos]`

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rv_dbus::DiagnosticKind;

#[tokio::main]
async fn main() {
    let escolha = std::env::args().nth(1).unwrap_or_else(|| "todos".into());
    let tipos: Vec<DiagnosticKind> = match escolha.as_str() {
        "bateria" => vec![DiagnosticKind::Battery],
        "termicos" => vec![DiagnosticKind::Thermal],
        "sem-fio" => vec![DiagnosticKind::Wireless],
        "firmware" => vec![DiagnosticKind::Firmware],
        _ => vec![
            DiagnosticKind::Battery,
            DiagnosticKind::Thermal,
            DiagnosticKind::Wireless,
            DiagnosticKind::Firmware,
        ],
    };
    for tipo in tipos {
        let cancelar = Arc::new(AtomicBool::new(false));
        match rv_core::diagnostics::run(tipo, |p, m| eprintln!("[{tipo}] {p} % {m}"), cancelar)
            .await
        {
            Ok(r) => println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default()),
            Err(e) => eprintln!("[{tipo}] erro: {e}"),
        }
    }
}
