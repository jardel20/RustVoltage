//! `rustvoltage-cli`: o mesmo controle do app, pela linha de comando (scripts e atalhos).
//!
//! Leituras (`status`, `history`) funcionam sem o helper. Escritas passam pelo helper
//! (`org.rustvoltage.Helper`) e podem esperar a senha do polkit: a chamada tem timeout de
//! 120 s. Em falha a CLI imprime uma mensagem amigável e sai com código diferente de zero.
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use rv_core::audio::{self, OutputPreset};
use rv_core::battery::ChargeStatus;
use rv_core::caps;
use rv_core::config;
use rv_core::diagnostics;
use rv_core::fan;
use rv_core::helper::{HelperProxy, friendly_error};
use rv_core::history::History;
use rv_core::power::{PowerProfile, PowerProfiles};
use rv_core::snapshot;
use rv_core::sysfs::SysfsRoot;
use rv_core::usbc::{ChargerMode, ChargerSummary, ChargerVerdict};
use rv_dbus::{DiagStatus, DiagnosticKind, DiagnosticResult, SettingKey, SsdHealth, limit};

/// Tempo máximo de uma escrita (inclui a espera pela senha do polkit).
const TIMEOUT_ESCRITA: Duration = Duration::from_secs(120);

#[derive(Parser)]
#[command(
    name = "rustvoltage-cli",
    version,
    about = "Controle do RustVoltage pela linha de comando"
)]
struct Cli {
    #[command(subcommand)]
    comando: Comando,
}

#[derive(Subcommand)]
enum Comando {
    /// Bateria, carregador, perfil de energia, CPU e estado do helper.
    Status {
        /// Saída em JSON (para scripts).
        #[arg(long)]
        json: bool,
    },
    /// Modo de carga, conservação e modo viagem.
    Battery {
        #[command(subcommand)]
        acao: Bateria,
    },
    /// Perfil de energia (power-profiles-daemon, sem root).
    Power {
        #[command(subcommand)]
        acao: Energia,
    },
    /// Fn Lock, câmera e carregamento USB.
    Device {
        dispositivo: Dispositivo,
        estado: Liga,
    },
    /// Ajustes avançados de CPU.
    Cpu {
        #[command(subcommand)]
        acao: Cpu,
    },
    /// Perfis do usuário.
    Profile {
        #[command(subcommand)]
        acao: Perfil,
    },
    /// Histórico de bateria e temperatura.
    History {
        /// Janela em horas.
        #[arg(long, default_value_t = 24)]
        hours: u32,
        /// Saída em JSON.
        #[arg(long)]
        json: bool,
    },
    /// Ventilador: sem subcomando mostra o modo atual.
    Fan {
        #[command(subcommand)]
        acao: Option<Ventilador>,
    },
    /// Hardware Scan: roda testes e mostra os resultados.
    Diag {
        #[command(subcommand)]
        acao: Diagnostico,
    },
    /// Saúde dos SSDs (SMART, lido pelo helper).
    Ssd {
        /// Saída em JSON.
        #[arg(long)]
        json: bool,
    },
    /// Áudio: grava a configuração em config.toml. O app aplica na próxima abertura
    /// ou pela tela Áudio (a CLI não sobe o PipeWire nem mexe no áudio em uso).
    Audio {
        #[command(subcommand)]
        acao: Audio,
    },
}

#[derive(Subcommand)]
enum Ventilador {
    /// Modo de preferência: silent (super silencioso), standard (padrão) ou efficient (dissipação eficiente).
    Mode { modo: ModoVentilador },
    /// Limpeza de poeira: alta rotação por um tempo e depois volta ao modo anterior.
    Clean {
        /// Duração em segundos (1 a 600).
        #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u32).range(1..=600))]
        secs: u32,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum ModoVentilador {
    Silent,
    Standard,
    Efficient,
}

#[derive(Subcommand)]
enum Diagnostico {
    /// Roda um teste: memory, disk, battery, cpu, thermal, wireless, firmware ou full.
    Run { tipo: String },
    /// Último resultado de cada teste.
    Last {
        /// Saída em JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Audio {
    /// Mostra a configuração e se o PipeWire responde.
    Status,
    /// Liga o aprimoramento de saída (Dinâmico, se estava desligado).
    Enable,
    /// Desliga o aprimoramento de saída.
    Disable,
    /// Troca a predefinição: dynamic, movie, music, voice, laptop, custom ou off.
    Preset { nome: String },
}

#[derive(Subcommand)]
enum Bateria {
    /// Define o modo de carga.
    Mode { modo: ModoCarga },
    /// Limite de carga: 80 a 100 (100 = sem limite). "off" equivale a 100.
    Limit { valor: String },
    /// Modo viagem: carrega até 100% (até encher, ou por N horas).
    Travel {
        /// Prazo em horas; sem prazo, termina quando a bateria encher.
        #[arg(long)]
        hours: Option<u32>,
        #[command(subcommand)]
        acao: Option<ViagemAcao>,
    },
}

#[derive(Subcommand)]
enum ViagemAcao {
    /// Cancela o modo viagem.
    Stop,
}

#[derive(Subcommand)]
enum Energia {
    /// Mostra ou troca o perfil de energia.
    Profile { valor: Option<PerfilArg> },
}

#[derive(Subcommand)]
enum Cpu {
    /// Preferência de energia (EPP), ex.: balance_performance.
    Epp { valor: String },
    /// Turbo da CPU.
    Turbo { estado: Liga },
    /// Teto de desempenho em percentual (10 a 100).
    MaxPerf {
        #[arg(value_parser = clap::value_parser!(u8).range(10..=100))]
        valor: u8,
    },
}

#[derive(Subcommand)]
enum Perfil {
    /// Lista os perfis do usuário.
    List,
    /// Aplica um perfil do usuário pelo id.
    Apply { id: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum ModoCarga {
    Fast,
    Standard,
    Conservation,
}

#[derive(Clone, Copy, ValueEnum)]
enum Dispositivo {
    FnLock,
    Camera,
    UsbCharging,
    FlipToBoot,
}

#[derive(Clone, Copy, ValueEnum)]
enum Liga {
    On,
    Off,
}

impl Liga {
    fn ligado(self) -> bool {
        matches!(self, Liga::On)
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum PerfilArg {
    #[value(name = "power-saver")]
    PowerSaver,
    Balanced,
    Performance,
}

impl PerfilArg {
    fn perfil(self) -> PowerProfile {
        match self {
            PerfilArg::PowerSaver => PowerProfile::PowerSaver,
            PerfilArg::Balanced => PowerProfile::Balanced,
            PerfilArg::Performance => PowerProfile::Performance,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("erro: não consegui iniciar o runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(executar(cli.comando)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("erro: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn executar(comando: Comando) -> Result<(), String> {
    match comando {
        Comando::Status { json } => status(json).await,
        Comando::Battery { acao } => match acao {
            Bateria::Mode { modo } => {
                let (chave, valor, rotulo) = match modo {
                    ModoCarga::Fast => (SettingKey::ChargeType, "Fast", "Carga rápida"),
                    ModoCarga::Standard => (SettingKey::ChargeType, "Standard", "Padrão"),
                    ModoCarga::Conservation => (SettingKey::ChargeType, "Long_Life", "Conservação"),
                };
                let caps = caps::probe(&SysfsRoot::new("/"));
                let (chave, valor) = if caps.charge_types.is_empty() {
                    // Sem charge_types, só existe conservation_mode (0/1).
                    if matches!(modo, ModoCarga::Fast) {
                        return Err("este modelo não tem carga rápida".into());
                    }
                    let ligado = matches!(modo, ModoCarga::Conservation);
                    (SettingKey::ConservationMode, if ligado { "1" } else { "0" })
                } else {
                    (chave, valor)
                };
                let proxy = conectar_escrita().await?;
                proxy
                    .set(
                        chave.as_str(),
                        &chave.validate(valor).map_err(|e| e.to_string())?,
                    )
                    .await
                    .map_err(|e| friendly_error(&e))?;
                println!("Modo de carga: {rotulo}");
                Ok(())
            }
            Bateria::Limit { valor } => {
                let limite = if valor.eq_ignore_ascii_case("off") {
                    100
                } else {
                    let n: u8 = valor
                        .parse()
                        .map_err(|_| format!("valor inválido: {valor} (use 80 a 100 ou off)"))?;
                    limit::check(n)?
                };
                let proxy = conectar_escrita().await?;
                proxy
                    .set_charge_limit(limite)
                    .await
                    .map_err(|e| friendly_error(&e))?;
                if limite == 100 {
                    println!("Limite de carga desligado");
                } else {
                    println!("Limite de carga: {limite} %");
                }
                Ok(())
            }
            Bateria::Travel { hours, acao } => {
                let proxy = conectar_escrita().await?;
                match acao {
                    Some(ViagemAcao::Stop) => {
                        proxy
                            .stop_travel_mode()
                            .await
                            .map_err(|e| friendly_error(&e))?;
                        println!("Modo viagem cancelado");
                    }
                    None => {
                        let horas = hours.unwrap_or(0);
                        proxy
                            .start_travel_mode(horas)
                            .await
                            .map_err(|e| friendly_error(&e))?;
                        if horas == 0 {
                            println!("Modo viagem ativo até a bateria encher");
                        } else {
                            println!("Modo viagem ativo por {horas} h");
                        }
                    }
                }
                Ok(())
            }
        },
        Comando::Power {
            acao: Energia::Profile { valor },
        } => {
            let bus = zbus::Connection::system()
                .await
                .map_err(|e| format!("barramento do sistema indisponível: {e}"))?;
            let ppd = PowerProfiles::connect(&bus)
                .await
                .map_err(|_| "power-profiles-daemon indisponível".to_string())?;
            match valor {
                None => {
                    let atual = ppd.active().await.map_err(|e| e.to_string())?;
                    println!("{}", atual.ppd_name());
                }
                Some(p) => {
                    ppd.set_active(p.perfil())
                        .await
                        .map_err(|e| e.to_string())?;
                    println!("Perfil de energia: {}", p.perfil().ppd_name());
                }
            }
            Ok(())
        }
        Comando::Device {
            dispositivo,
            estado,
        } => {
            let chave = match dispositivo {
                Dispositivo::FnLock => SettingKey::FnLock,
                Dispositivo::Camera => SettingKey::CameraPower,
                Dispositivo::UsbCharging => SettingKey::UsbCharging,
                Dispositivo::FlipToBoot => SettingKey::FlipToBoot,
            };
            let valor = if estado.ligado() { "1" } else { "0" };
            let proxy = conectar_escrita().await?;
            proxy
                .set(chave.as_str(), valor)
                .await
                .map_err(|e| friendly_error(&e))?;
            println!(
                "{chave}: {}",
                if estado.ligado() {
                    "ligado"
                } else {
                    "desligado"
                }
            );
            Ok(())
        }
        Comando::Cpu { acao } => {
            let (chave, valor) = match acao {
                Cpu::Epp { valor } => (SettingKey::CpuEpp, valor),
                Cpu::Turbo { estado } => (
                    SettingKey::CpuNoTurbo,
                    if estado.ligado() { "0" } else { "1" }.to_owned(),
                ),
                Cpu::MaxPerf { valor } => (SettingKey::CpuMaxPerfPct, valor.to_string()),
            };
            let valor = chave.validate(&valor).map_err(|e| e.to_string())?;
            let proxy = conectar_escrita().await?;
            proxy
                .set(chave.as_str(), &valor)
                .await
                .map_err(|e| friendly_error(&e))?;
            println!("{chave}: {valor}");
            Ok(())
        }
        Comando::Profile { acao } => match acao {
            Perfil::List => {
                let cfg = config::load();
                for p in &cfg.profiles {
                    println!("{}\t{}", p.id, p.name);
                }
                if cfg.profiles.is_empty() {
                    println!(
                        "Nenhum perfil. Os exemplos padrão aparecem na primeira execução do app."
                    );
                }
                Ok(())
            }
            Perfil::Apply { id } => aplicar_perfil(&id).await,
        },
        Comando::History { hours, json } => historico(hours, json),
        Comando::Fan { acao } => ventilador(acao).await,
        Comando::Diag { acao } => match acao {
            Diagnostico::Run { tipo } => diag_rodar(&tipo).await,
            Diagnostico::Last { json } => diag_ultimos(json).await,
        },
        Comando::Ssd { json } => ssd(json).await,
        Comando::Audio { acao } => audio_comando(acao),
    }
}

/// Conexão de escrita: barramento de sistema (ou de sessão em `RV_HELPER_BUS=session`),
/// com timeout longo porque o polkit pode pedir senha.
async fn conectar_escrita() -> Result<HelperProxy<'static>, String> {
    let builder = match std::env::var("RV_HELPER_BUS").as_deref() {
        Ok("session") => zbus::connection::Builder::session(),
        _ => zbus::connection::Builder::system(),
    };
    let conexao = builder
        .method_timeout(TIMEOUT_ESCRITA)
        .build()
        .await
        .map_err(|e| format!("barramento indisponível: {e}"))?;
    let proxy = HelperProxy::new(&conexao)
        .await
        .map_err(|e| friendly_error(&e))?;
    // Confirma que o helper responde antes de qualquer escrita.
    proxy.version().await.map_err(|e| friendly_error(&e))?;
    Ok(proxy)
}

async fn status(json: bool) -> Result<(), String> {
    let raiz = SysfsRoot::new("/");
    let mut caps = caps::probe(&raiz);
    let bus = zbus::Connection::system().await.ok();
    let mut perfil = None;
    if let Some(bus) = &bus {
        let _ = caps::probe_dbus(&mut caps, bus).await;
        if let Ok(ppd) = PowerProfiles::connect(bus).await {
            perfil = ppd.active().await.ok();
        }
    }
    let snap = snapshot::read_snapshot(&raiz, &caps);
    let helper = match conectar_leitura().await {
        Ok(proxy) => {
            let versao = proxy.version().await.unwrap_or_default();
            let viagem = proxy.travel_mode_until().await.unwrap_or(0);
            // 0 = sem limite (a propriedade só vale 80..=99 quando ativo).
            let limite = proxy.charge_limit().await.ok().filter(|v| *v != 0);
            Some((versao, viagem, limite))
        }
        Err(_) => None,
    };
    let ventilador = fan::current(&raiz);

    if json {
        let saida = serde_json::json!({
            "perfil": perfil.map(|p| p.ppd_name()),
            "helper": helper.as_ref().map(|(v, t, _)| serde_json::json!({
                "estado": "ok", "versao": v, "viagem_ate": t,
            })).unwrap_or(serde_json::json!({"estado": "ausente"})),
            "limite_carga": helper.as_ref().map(|(_, _, l)| l.unwrap_or(100)),
            "ventilador": ventilador,
            "leitura": snap,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&saida).map_err(|e| e.to_string())?
        );
        return Ok(());
    }

    match &snap.battery {
        Some(b) => println!(
            "Bateria: {:.0}% ({}), saúde {}%, {} W",
            b.percent,
            rotulo_bateria(b.status),
            numero(b.health_percent),
            numero(b.power_w)
        ),
        None => println!("Bateria: não encontrada"),
    }
    imprimir_carregador(&snap.charger);
    println!(
        "Perfil de energia: {}",
        perfil.map(rotulo_perfil).unwrap_or("indisponível")
    );
    println!(
        "Limite de carga: {}",
        match &helper {
            Some((_, _, Some(l))) => format!("{l} %"),
            Some((_, _, None)) => "sem limite".into(),
            None => "indisponível (helper ausente)".into(),
        }
    );
    println!(
        "Modo do ventilador: {}",
        match ventilador {
            Some(modo) => nome_modo_ventilador(modo),
            None => "indisponível".into(),
        }
    );
    println!(
        "Helper: {}",
        match &helper {
            Some((v, _, _)) => format!("ok (versão {v})"),
            None => "ausente (somente leitura)".into(),
        }
    );
    Ok(())
}

/// Nome de um modo do ventilador, como a interface mostra.
fn nome_modo_ventilador(modo: u8) -> String {
    fan::modes()
        .into_iter()
        .find(|m| m.value == modo)
        .map(|m| format!("{} ({modo})", m.name))
        .unwrap_or_else(|| modo.to_string())
}

/// Ventilador: sem argumentos mostra o modo; `mode` troca a preferência; `clean` faz a limpeza.
async fn ventilador(acao: Option<Ventilador>) -> Result<(), String> {
    match acao {
        None => {
            let modo = fan::current(&SysfsRoot::new("/"))
                .ok_or_else(|| "modo do ventilador indisponível nesta máquina".to_string())?;
            println!("Modo do ventilador: {}", nome_modo_ventilador(modo));
            Ok(())
        }
        Some(Ventilador::Mode { modo }) => {
            let (valor, rotulo) = match modo {
                ModoVentilador::Silent => ("0", "super silencioso"),
                ModoVentilador::Standard => ("1", "padrão"),
                ModoVentilador::Efficient => ("4", "dissipação eficiente"),
            };
            let proxy = conectar_escrita().await?;
            proxy
                .set(SettingKey::FanMode.as_str(), valor)
                .await
                .map_err(|e| friendly_error(&e))?;
            println!("Modo do ventilador: {rotulo}");
            Ok(())
        }
        Some(Ventilador::Clean { secs }) => {
            let proxy = conectar_escrita().await?;
            proxy
                .start_fan_dust_cleaning(secs)
                .await
                .map_err(|e| friendly_error(&e))?;
            println!("Limpeza de poeira por {secs} s; o ventilador volta ao modo anterior sozinho");
            Ok(())
        }
    }
}

/// Texto curto de um status de teste.
fn rotulo_status_diag(status: DiagStatus) -> &'static str {
    match status {
        DiagStatus::Pass => "OK",
        DiagStatus::Warning => "aviso",
        DiagStatus::Fail => "falhou",
        DiagStatus::Skipped => "ignorado",
        DiagStatus::Cancelled => "cancelado",
    }
}

fn imprimir_diagnostico(r: &DiagnosticResult) {
    println!(
        "{}: {} · {}",
        r.kind,
        rotulo_status_diag(r.status),
        r.summary
    );
    for d in &r.details {
        println!(
            "  - {}: {} [{}]",
            d.label,
            d.value,
            rotulo_status_diag(d.status)
        );
    }
}

/// Roda um teste no terminal, com progresso. Ctrl+C cancela o teste em andamento.
async fn diag_rodar(tipo: &str) -> Result<(), String> {
    let kind: DiagnosticKind = tipo.parse()?;
    let cancelar = Arc::new(AtomicBool::new(false));
    let para_cancelar = Arc::clone(&cancelar);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            para_cancelar.store(true, Ordering::Relaxed);
        }
    });
    let resultado = diagnostics::run(
        kind,
        |percent: u8, mensagem: &str| eprintln!("{percent:>3} % {mensagem}"),
        cancelar,
    )
    .await
    .map_err(|e| e.to_string())?;
    imprimir_diagnostico(&resultado);
    Ok(())
}

async fn diag_ultimos(json: bool) -> Result<(), String> {
    let mapa = diagnostics::ultimos().await;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&mapa).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if mapa.is_empty() {
        println!("Nenhum teste executado ainda.");
    }
    for r in mapa.values() {
        imprimir_diagnostico(r);
    }
    Ok(())
}

/// Saúde dos SSDs pelo helper (leitura, sem senha).
async fn ssd(json: bool) -> Result<(), String> {
    let proxy = conectar_leitura().await?;
    let texto = proxy.ssd_health().await.map_err(|e| friendly_error(&e))?;
    let saude: SsdHealth = serde_json::from_str(&texto).map_err(|e| e.to_string())?;
    if json {
        let valor: serde_json::Value = serde_json::from_str(&texto).map_err(|e| e.to_string())?;
        println!(
            "{}",
            serde_json::to_string_pretty(&valor).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if saude.devices.is_empty() {
        println!("Nenhum SSD encontrado.");
    }
    for d in &saude.devices {
        let mostra = |v: Option<u64>| v.map_or("—".to_string(), |x| x.to_string());
        println!("{} {}", d.device, d.model);
        if let Some(erro) = &d.error {
            println!("  erro: {erro}");
            continue;
        }
        println!(
            "  desgaste: {} %, reserva: {} %, gravados: {} bytes, lidos: {} bytes",
            d.percentage_used.map_or("—".into(), |v| v.to_string()),
            d.available_spare.map_or("—".into(), |v| v.to_string()),
            mostra(d.data_written_bytes),
            mostra(d.data_read_bytes),
        );
        println!(
            "  ligado: {} h, ciclos: {}, desligamentos inseguros: {}, erros de mídia: {}",
            mostra(d.power_on_hours),
            mostra(d.power_cycles),
            mostra(d.unsafe_shutdowns),
            mostra(d.media_errors),
        );
        println!(
            "  temperatura: {}, SMART: {}",
            d.temperature_c.map_or("—".into(), |t| format!("{t:.0} °C")),
            match d.smart_passed {
                Some(true) => "ok",
                Some(false) => "falha",
                None => "—",
            }
        );
    }
    Ok(())
}

/// Predefinição de saída pelo nome usado na CLI.
fn predefinicao_de(nome: &str) -> Result<OutputPreset, String> {
    Ok(match nome {
        "off" => OutputPreset::Off,
        "dynamic" => OutputPreset::Dynamic,
        "movie" => OutputPreset::Movie,
        "music" => OutputPreset::Music,
        "voice" => OutputPreset::Voice,
        "laptop" => OutputPreset::LaptopSpeakers,
        "custom" => OutputPreset::Custom,
        outro => return Err(format!("predefinição desconhecida: {outro}")),
    })
}

/// Áudio pela CLI: só mexe no config.toml (o motor de áudio fica com o app).
fn audio_comando(acao: Audio) -> Result<(), String> {
    let mut cfg = config::load();
    match acao {
        Audio::Status => {
            let pipewire = audio::discover().is_ok();
            println!(
                "Aprimoramento de saída: {}",
                if cfg.audio.output.preset == OutputPreset::Off {
                    "desligado".to_string()
                } else {
                    format!("ligado ({:?})", cfg.audio.output.preset)
                }
            );
            println!(
                "Supressão de ruído do microfone: {}",
                if cfg.audio.input.noise_suppression {
                    "ligada"
                } else {
                    "desligada"
                }
            );
            println!(
                "PipeWire: {}",
                if pipewire {
                    "responde"
                } else {
                    "não responde"
                }
            );
            return Ok(());
        }
        Audio::Enable => {
            if cfg.audio.output.preset == OutputPreset::Off {
                cfg.audio.output.preset = OutputPreset::Dynamic;
            }
        }
        Audio::Disable => cfg.audio.output.preset = OutputPreset::Off,
        Audio::Preset { nome } => cfg.audio.output.preset = predefinicao_de(&nome)?,
    }
    config::save(&cfg).map_err(|e| e.to_string())?;
    println!("Configuração de áudio gravada. O app aplica a mudança ao abrir ou pela tela Áudio.");
    Ok(())
}

/// Texto em pt-BR de cada estado da bateria (a saída `--json` mantém os nomes estáveis).
fn rotulo_bateria(estado: ChargeStatus) -> &'static str {
    match estado {
        ChargeStatus::Charging => "carregando",
        ChargeStatus::Discharging => "descarregando",
        ChargeStatus::Full => "cheia",
        ChargeStatus::NotCharging => "não está carregando",
        ChargeStatus::Unknown => "estado desconhecido",
    }
}

/// Carregador: tomada, porta, modo, carga e veredito (ou consumo, fora da tomada).
fn imprimir_carregador(c: &ChargerSummary) {
    if !c.connected {
        println!(
            "Carregador: desconectado, na bateria (consumo {} W)",
            numero(c.battery_power_w)
        );
        return;
    }
    let porta = c.port.as_deref().unwrap_or("porta não identificada");
    println!("Carregador: conectado, {porta}, {}", rotulo_modo(c.mode));
    match c.charging_power_w {
        Some(w) => println!("Carga: carregando a {} W", numero(w)),
        None if c.conservation => println!("Carga: sem carregar (modo conservação)"),
        None => println!("Carga: sem carregar"),
    }
    println!("Avaliação: {}", rotulo_carregador(c.verdict));
}

/// Número com uma casa decimal e vírgula (pt-BR).
fn numero(valor: f32) -> String {
    format!("{valor:.1}").replace('.', ",")
}

/// Modo de energia anunciado pela porta USB-C.
fn rotulo_modo(modo: ChargerMode) -> &'static str {
    match modo {
        ChargerMode::UsbPd => "USB Power Delivery",
        ChargerMode::Usb3A => "USB-C 3 A",
        ChargerMode::Usb15A => "USB-C 1,5 A",
        ChargerMode::UsbDefault => "USB padrão",
        ChargerMode::Unknown => "modo desconhecido",
    }
}

/// Veredito do carregador. `Unknown` = conectado, sem informação suficiente para avaliar.
fn rotulo_carregador(veredito: ChargerVerdict) -> &'static str {
    match veredito {
        ChargerVerdict::None => "nenhum (fora da tomada)",
        ChargerVerdict::Weak => "fraco",
        ChargerVerdict::Ok => "adequado",
        ChargerVerdict::Unknown => "desconhecido",
    }
}

/// Nome do perfil de energia em pt-BR.
fn rotulo_perfil(perfil: PowerProfile) -> &'static str {
    match perfil {
        PowerProfile::PowerSaver => "economia",
        PowerProfile::Balanced => "equilibrado",
        PowerProfile::Performance => "desempenho",
    }
}

async fn conectar_leitura() -> Result<HelperProxy<'static>, String> {
    let bus = match std::env::var("RV_HELPER_BUS").as_deref() {
        Ok("session") => zbus::Connection::session().await,
        _ => zbus::Connection::system().await,
    }
    .map_err(|e| e.to_string())?;
    let proxy = HelperProxy::new(&bus).await.map_err(|e| e.to_string())?;
    proxy.version().await.map_err(|e| e.to_string())?;
    Ok(proxy)
}

async fn aplicar_perfil(id: &str) -> Result<(), String> {
    let cfg = config::load();
    let perfil = cfg
        .profiles
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| format!("perfil \"{id}\" não encontrado"))?;
    let bus = zbus::Connection::system()
        .await
        .map_err(|e| format!("barramento do sistema indisponível: {e}"))?;
    if let (Some(pp), Ok(ppd)) = (perfil.power_profile, PowerProfiles::connect(&bus).await) {
        ppd.set_active(pp).await.map_err(|e| e.to_string())?;
    }
    if !perfil.settings.is_empty() {
        let proxy = conectar_escrita().await?;
        for (chave, valor) in &perfil.settings {
            proxy
                .set(chave.as_str(), valor)
                .await
                .map_err(|e| friendly_error(&e))?;
        }
    }
    println!("Perfil \"{}\" aplicado", perfil.name);
    Ok(())
}

fn historico(horas: u32, json: bool) -> Result<(), String> {
    let hist = History::open_default().map_err(|e| e.to_string())?;
    let agora = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let de = agora - i64::from(horas) * 3600;
    let pontos = hist
        .downsample(de, agora, if json { 288 } else { 24 })
        .map_err(|e| e.to_string())?;
    if json {
        let lista: Vec<_> = pontos
            .iter()
            .map(|s| {
                serde_json::json!({
                    "ts": s.ts, "percent": s.percent, "power_w": s.power_w,
                    "cpu_temp_c": s.cpu_temp_c, "ac_online": s.ac_online,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&lista).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if pontos.is_empty() {
        println!("Sem amostras nas últimas {horas} h.");
        return Ok(());
    }
    println!("{:>17}  {:>6}  {:>7}  {:>6}", "horário", "bat %", "W", "°C");
    for s in &pontos {
        let quando = chrono_rotulo(s.ts);
        let temp = s
            .cpu_temp_c
            .map(|t| format!("{t:.0}"))
            .unwrap_or_else(|| "-".into());
        println!(
            "{quando:>17}  {:>6.0}  {:>7.1}  {temp:>6}",
            s.percent, s.power_w
        );
    }
    Ok(())
}

/// Horário local "dd/mm HH:MM".
fn chrono_rotulo(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%d/%m %H:%M").to_string())
        .unwrap_or_else(|| ts.to_string())
}
