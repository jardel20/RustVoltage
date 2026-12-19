//! Binário `rustvoltage-helper`. Só faz a leitura das flags, o log e o ciclo de vida;
//! a lógica está na biblioteca.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use rv_helper::authz::PolkitAuthorizer;
use rv_helper::{Config, Engine, serve, sleep};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

const USAGE: &str =
    "uso: rustvoltage-helper [--sysfs-root <dir>] [--state-dir <dir>] [--session-bus] [--version]

  --sysfs-root <dir>  raiz do sysfs (padrão /; só para testes)
  --state-dir <dir>   diretório do estado (padrão: $STATE_DIRECTORY, ou /var/lib/rustvoltage)
  --session-bus       registra o serviço no barramento de sessão (testes manuais)
  --version           mostra a versão e sai";

/// Diretório de estado padrão. Lê `$STATE_DIRECTORY` (o systemd define) e cai para
/// `/var/lib/rustvoltage`.
fn default_state_dir() -> PathBuf {
    std::env::var("STATE_DIRECTORY")
        .ok()
        .and_then(|v| v.split(':').next().map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/var/lib/rustvoltage"))
}

struct Opts {
    sysfs_root: PathBuf,
    state_dir: Option<PathBuf>,
    session_bus: bool,
}

enum Command {
    Run(Opts),
    Version,
    Help,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut opts = Opts {
        sysfs_root: PathBuf::from("/"),
        state_dir: None,
        session_bus: false,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sysfs-root" => opts.sysfs_root = next_value(&mut args, &arg)?.into(),
            "--state-dir" => opts.state_dir = Some(next_value(&mut args, &arg)?.into()),
            "--session-bus" => opts.session_bus = true,
            "--version" => return Ok(Command::Version),
            "-h" | "--help" => return Ok(Command::Help),
            outro => return Err(format!("argumento desconhecido: {outro}")),
        }
    }
    Ok(Command::Run(opts))
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("{flag} precisa de um valor"))
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // Sem horário e sem cor: o journald já registra os dois.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .init();
}

fn main() -> ExitCode {
    init_tracing();
    match parse_args(std::env::args().skip(1)) {
        Ok(Command::Version) => {
            println!("rustvoltage-helper {}", rv_helper::VERSION);
            ExitCode::SUCCESS
        }
        Ok(Command::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Command::Run(opts)) => match run(opts) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                tracing::error!("{e:#}");
                ExitCode::FAILURE
            }
        },
        Err(msg) => {
            eprintln!("{msg}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run(opts: Opts) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(serve_until_signal(opts))
}

async fn serve_until_signal(opts: Opts) -> anyhow::Result<()> {
    // O polkit responde pelo barramento do sistema, mesmo em modo --session-bus.
    // Esperar senha pode levar um tempo, então o timeout de método é longo.
    let system = zbus::connection::Builder::system()
        .method_timeout(Duration::from_secs(120))
        .build()
        .await
        .context("barramento do sistema indisponível")?;
    let authz = Arc::new(
        PolkitAuthorizer::new(system.clone())
            .await
            .context("não consegui falar com o polkit")?,
    );
    let engine = Engine::new(
        &Config {
            sysfs_root: opts.sysfs_root,
            state_dir: opts.state_dir.unwrap_or_else(default_state_dir),
        },
        authz,
    )
    .context("não consegui carregar o estado")?;

    let builder = if opts.session_bus {
        zbus::connection::Builder::session()
    } else {
        zbus::connection::Builder::system()
    };
    let _conn = serve(builder, Arc::clone(&engine))
        .await
        .context("não consegui registrar o serviço no barramento")?;
    tracing::info!("serviço {} pronto", rv_dbus::BUS_NAME);

    // Reaplicar depois do resume é best-effort: sem login1 (ex.: sessão de teste), segue.
    let sleep_engine = Arc::clone(&engine);
    tokio::spawn(async move {
        if let Err(e) = sleep::listen(system, sleep_engine).await {
            tracing::warn!(erro = %e, "sem escuta de suspensão (login1); reaplicação após resume desativada");
        }
    });

    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    tracing::info!("encerrando o helper");
    Ok(())
}
