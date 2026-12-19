//! RustVoltage: painel de bateria, energia e dispositivos para o Yoga Slim 7 (NixOS).
//!
//! Arquitetura: o laço do Slint roda na thread principal; o controlador (coleta, ações,
//! histórico, regras) roda num runtime tokio de fundo. A UI manda `Cmd` pelo canal e o
//! controlador devolve `MsgUi` pelo `invoke_from_event_loop`.
//!
//! Opções: `--hidden` (inicia na bandeja), `--demo` (dados falsos), `--version`.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use rv_core::config;
use slint::{CloseRequestResponse, ComponentHandle, SharedString};
use tokio::sync::mpsc::unbounded_channel;

mod controller;
mod convert;
mod demo;
mod helper_link;
mod instance;
mod model;
mod notify;
mod shot;
mod tray;
mod vm;

slint::include_modules!();

use controller::{Cmd, Controlador, MotorAudio, Saida, Visibilidade};
use model::{Janela, MsgUi};
use vm::Contexto;

struct Opcoes {
    oculto: bool,
    demo: bool,
    versao: bool,
    ajuda: bool,
}

fn ler_opcoes() -> anyhow::Result<Opcoes> {
    let mut o = Opcoes {
        oculto: false,
        demo: false,
        versao: false,
        ajuda: false,
    };
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--hidden" => o.oculto = true,
            "--demo" => o.demo = true,
            "--version" | "-V" => o.versao = true,
            "--help" | "-h" => o.ajuda = true,
            outro => anyhow::bail!("argumento desconhecido: {outro} (use --help)"),
        }
    }
    Ok(o)
}

fn iniciar_registros() {
    let filtro = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filtro)
        .with_writer(std::io::stderr)
        .init();
}

fn perfil_de(p: PowerProfile) -> rv_core::power::PowerProfile {
    match p {
        PowerProfile::Economy => rv_core::power::PowerProfile::PowerSaver,
        PowerProfile::Balanced => rv_core::power::PowerProfile::Balanced,
        PowerProfile::Performance => rv_core::power::PowerProfile::Performance,
    }
}

fn main() -> anyhow::Result<()> {
    let opcoes = ler_opcoes()?;
    if opcoes.ajuda {
        println!("uso: rustvoltage [--hidden] [--demo] [--version]");
        return Ok(());
    }
    if opcoes.versao {
        println!("rustvoltage {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    iniciar_registros();
    shot::iniciar();
    let captura = shot::caminho_captura();

    if opcoes.demo {
        return demo::executar(captura);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("não consegui criar o runtime")?;

    // Instância única (não vale na captura, que precisa rodar sempre).
    let (ativar_tx, mut ativar_rx) = unbounded_channel::<()>();
    let _instancia = if captura.is_none() {
        match rt.block_on(instance::adquirir(ativar_tx)) {
            instance::Instancia::JaExiste => {
                tracing::info!("outra instância já está rodando; ela foi ativada");
                return Ok(());
            }
            instance::Instancia::Principal(guarda) => Some(guarda),
            instance::Instancia::SemBarramento => None,
        }
    } else {
        None
    };

    // Motor de áudio: criado fora da thread do Slint (o PipeWire é consultado na criação).
    let dir_audio = rv_core::audio::default_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("rustvoltage-audio"));
    let motor = rt
        .block_on(tokio::task::spawn_blocking(move || {
            rv_core::audio::AudioEngine::new(dir_audio)
        }))
        .map(MotorAudio::novo)
        .context("não consegui preparar o áudio")?;

    let ui = AppWindow::new().context("não consegui criar a janela")?;

    let visibilidade = Arc::new(Visibilidade {
        visivel: AtomicBool::new(false),
        acordar: tokio::sync::Notify::new(),
    });
    let contexto = Contexto {
        visibilidade: visibilidade.clone(),
        bandeja_ativa: Arc::new(AtomicBool::new(false)),
        fechar_na_bandeja: Arc::new(AtomicBool::new(true)),
    };

    // Saída do controlador: agenda a mudança no laço do Slint.
    let weak = ui.as_weak();
    let ctx_saida = contexto.clone();
    let saida: Saida = Arc::new(move |msg: MsgUi| {
        let weak = weak.clone();
        let ctx = ctx_saida.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                vm::aplicar(&ui, msg, &ctx);
            }
        });
    });

    // Ativação vinda de outra execução: mostra a janela.
    {
        let saida = saida.clone();
        rt.spawn(async move {
            while ativar_rx.recv().await.is_some() {
                saida(MsgUi::Janela(Janela::Mostrar));
            }
        });
    }

    let (cmd_tx, cmd_rx) = unbounded_channel::<Cmd>();
    ligar_callbacks(&ui, &cmd_tx);

    let sobre = shot::sobreposicoes();
    let controlador = rt.block_on(Controlador::criar(
        saida.clone(),
        cmd_rx,
        visibilidade.clone(),
        sobre,
        motor.clone(),
    ));

    // Bandeja (opcional). Sem host SNI, o app segue sem ela e fechar = sair.
    let mut controlador = controlador;
    let handle = if captura.is_none() {
        rt.block_on(tray::iniciar(cmd_tx.clone(), visibilidade.clone()))
    } else {
        None
    };
    if let Some(handle) = handle {
        controlador.definir_bandeja(handle);
        contexto.bandeja_ativa.store(true, Ordering::Relaxed);
    }

    // Janela no início: escondida quando --hidden ou "iniciar minimizado" (e há bandeja).
    let cfg = config::load();
    let iniciar_oculto = (opcoes.oculto || cfg.start_minimized_to_tray)
        && contexto.bandeja_ativa.load(Ordering::Relaxed)
        && captura.is_none();

    let pagina = shot::sobreposicoes()
        .pagina
        .unwrap_or_else(|| "home".to_string());
    ui.global::<AppState>()
        .set_current_page(demo::pagina_de(&pagina));

    // Fechar a janela: vai para a bandeja (se configurado e disponível) ou encerra.
    {
        let ctx = contexto.clone();
        ui.window().on_close_requested(move || {
            let na_bandeja = ctx.bandeja_ativa.load(Ordering::Relaxed)
                && ctx.fechar_na_bandeja.load(Ordering::Relaxed);
            if na_bandeja {
                ctx.visibilidade.visivel.store(false, Ordering::Relaxed);
                ctx.visibilidade.acordar.notify_one();
            } else {
                let _ = slint::quit_event_loop();
            }
            CloseRequestResponse::HideWindow
        });
    }

    rt.spawn(controlador.executar());

    if let Some(caminho) = captura {
        return executar_captura(&ui, caminho, &visibilidade, rt, &motor);
    }

    if !iniciar_oculto {
        ui.show().context("não consegui mostrar a janela")?;
        visibilidade.visivel.store(true, Ordering::Relaxed);
    }

    slint::run_event_loop_until_quit().context("laço de eventos falhou")?;
    // Sair pela janela ou pela bandeja cai aqui: os pipelines de áudio são desligados.
    motor.encerrar();
    drop(rt);
    Ok(())
}

/// Espera a primeira leitura real chegar à UI, tira o PNG da janela e encerra.
fn executar_captura(
    ui: &AppWindow,
    caminho: std::path::PathBuf,
    visibilidade: &Arc<Visibilidade>,
    rt: tokio::runtime::Runtime,
    motor: &Arc<MotorAudio>,
) -> anyhow::Result<()> {
    let inicio = Instant::now();
    let fraca = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(200),
        move || {
            let pronto = vm::vivos_aplicados() >= 2 || inicio.elapsed() > Duration::from_secs(10);
            if !pronto {
                return;
            }
            if let Some(Err(e)) = fraca.upgrade().map(|ui| shot::capturar(&ui, &caminho)) {
                eprintln!("{e}");
            }
            let _ = slint::quit_event_loop();
        },
    );
    ui.show().context("não consegui mostrar a janela")?;
    visibilidade.visivel.store(true, Ordering::Relaxed);
    slint::run_event_loop_until_quit().context("laço de eventos falhou")?;
    drop(timer);
    motor.encerrar();
    drop(rt);
    Ok(())
}

/// Liga os callbacks da UI ao canal de comandos (executam na thread da UI, sem bloquear).
fn ligar_callbacks(ui: &AppWindow, tx: &tokio::sync::mpsc::UnboundedSender<Cmd>) {
    let app = ui.global::<AppState>();

    let t = tx.clone();
    app.on_page_selected(move |pagina: Page| {
        let _ = t.send(Cmd::PaginaSelecionada);
        match pagina {
            Page::Ssd => {
                let _ = t.send(Cmd::SsdAtualizar);
            }
            Page::Audio => {
                let _ = t.send(Cmd::AudioAtualizar);
            }
            _ => {}
        }
    });
    let t = tx.clone();
    app.on_set_charge_limit(move |v: i32| {
        let _ = t.send(Cmd::LimiteCarga(v));
    });
    let t = tx.clone();
    app.on_set_fan_mode(move |v: i32| {
        let _ = t.send(Cmd::Ventilador(v.clamp(0, 255) as u8));
    });
    let t = tx.clone();
    app.on_fan_dust_cleaning(move |segundos: i32| {
        let _ = t.send(Cmd::LimpezaPoeira(segundos.max(0) as u32));
    });
    let t = tx.clone();
    app.on_set_flip_to_boot(move |ligado| {
        let _ = t.send(Cmd::FlipToBoot(ligado));
    });
    let t = tx.clone();
    app.on_audio_set_output(move |ligado| {
        let _ = t.send(Cmd::AudioSaida(ligado));
    });
    let t = tx.clone();
    app.on_audio_set_preset(move |nome: SharedString| {
        let _ = t.send(Cmd::AudioPredefinido(nome.to_string()));
    });
    let t = tx.clone();
    app.on_audio_set_band(move |indice: i32, ganho: f32| {
        let _ = t.send(Cmd::AudioBanda(indice, ganho));
    });
    let t = tx.clone();
    app.on_audio_set_noise(move |ligado| {
        let _ = t.send(Cmd::AudioRuido(ligado));
    });
    let t = tx.clone();
    app.on_audio_set_conference(move |modo: SharedString| {
        let _ = t.send(Cmd::AudioModo(modo.to_string()));
    });
    let t = tx.clone();
    app.on_audio_refresh(move || {
        let _ = t.send(Cmd::AudioAtualizar);
    });
    let t = tx.clone();
    app.on_diag_run(move |tipo: SharedString| {
        let _ = t.send(Cmd::Diagnostico(tipo.to_string()));
    });
    let t = tx.clone();
    app.on_diag_cancel(move |tipo: SharedString| {
        let _ = t.send(Cmd::CancelarDiagnostico(tipo.to_string()));
    });
    let t = tx.clone();
    app.on_ssd_refresh(move || {
        let _ = t.send(Cmd::SsdAtualizar);
    });
    // Teste de pixels: tela cheia enquanto o overlay está aberto.
    let janela = ui.as_weak();
    app.on_pixel_test_changed(move |tela_cheia| {
        if let Some(ui) = janela.upgrade() {
            ui.window().set_fullscreen(tela_cheia);
        }
    });
    let t = tx.clone();
    app.on_refresh_now(move || {
        let _ = t.send(Cmd::Atualizar);
    });
    let t = tx.clone();
    app.on_helper_retry(move || {
        let _ = t.send(Cmd::HelperTentar);
    });
    let t = tx.clone();
    app.on_set_charge_mode(move |modo: SharedString| {
        let _ = t.send(Cmd::ModoCarga(modo.to_string()));
    });
    let t = tx.clone();
    app.on_set_conservation_mode(move |ligado| {
        let _ = t.send(Cmd::Conservacao(ligado));
    });
    let t = tx.clone();
    app.on_start_travel_mode(move |ate_encher, horas| {
        let _ = t.send(Cmd::Viagem { ate_encher, horas });
    });
    let t = tx.clone();
    app.on_cancel_travel_mode(move || {
        let _ = t.send(Cmd::CancelarViagem);
    });
    let t = tx.clone();
    app.on_set_power_profile(move |p| {
        let _ = t.send(Cmd::PerfilEnergia(perfil_de(p)));
    });
    let t = tx.clone();
    app.on_set_epp(move |v: SharedString| {
        let _ = t.send(Cmd::Epp(v.to_string()));
    });
    let t = tx.clone();
    app.on_set_turbo(move |ligado| {
        let _ = t.send(Cmd::Turbo(ligado));
    });
    let t = tx.clone();
    app.on_set_perf_cap(move |v| {
        let _ = t.send(Cmd::TetoDesempenho(v));
    });
    let t = tx.clone();
    app.on_set_fn_lock(move |ligado| {
        let _ = t.send(Cmd::FnLock(ligado));
    });
    let t = tx.clone();
    app.on_set_camera(move |ligado| {
        let _ = t.send(Cmd::Camera(ligado));
    });
    let t = tx.clone();
    app.on_set_usb_charging(move |ligado| {
        let _ = t.send(Cmd::UsbCarregamento(ligado));
    });
    let t = tx.clone();
    app.on_set_kbd_backlight(move |v| {
        let _ = t.send(Cmd::LuzTeclado(v));
    });
    let t = tx.clone();
    app.on_set_brightness(move |v| {
        let _ = t.send(Cmd::Brilho(v));
    });
    let t = tx.clone();
    app.on_history_range_changed(move |faixa: SharedString| {
        let _ = t.send(Cmd::Faixa(faixa.to_string()));
    });
    let t = tx.clone();
    app.on_rule_save(move |r| {
        let _ = t.send(Cmd::RegraSalvar(vm::regra_de_vm(&r)));
    });
    let t = tx.clone();
    app.on_rule_delete(move |id: SharedString| {
        let _ = t.send(Cmd::RegraExcluir(id.to_string()));
    });
    let t = tx.clone();
    app.on_rule_set_enabled(move |id: SharedString, ligado| {
        let _ = t.send(Cmd::RegraHabilitar(id.to_string(), ligado));
    });
    let t = tx.clone();
    app.on_profile_save(move |p| {
        let _ = t.send(Cmd::PerfilSalvar(vm::perfil_de_vm(&p)));
    });
    let t = tx.clone();
    app.on_profile_delete(move |id: SharedString| {
        let _ = t.send(Cmd::PerfilExcluir(id.to_string()));
    });
    let t = tx.clone();
    app.on_profile_activate(move |id: SharedString| {
        let _ = t.send(Cmd::PerfilAtivar(id.to_string()));
    });
    let t = tx.clone();
    app.on_set_setting_text(move |chave: SharedString, valor: SharedString| {
        let _ = t.send(Cmd::AjusteTexto(chave.to_string(), valor.to_string()));
    });
    let t = tx.clone();
    app.on_set_setting_bool(move |chave: SharedString, valor| {
        let _ = t.send(Cmd::AjusteBool(chave.to_string(), valor));
    });
    let t = tx.clone();
    app.on_set_setting_int(move |chave: SharedString, valor| {
        let _ = t.send(Cmd::AjusteInt(chave.to_string(), valor));
    });
    let t = tx.clone();
    app.on_copy_system_info(move || {
        let _ = t.send(Cmd::CopiarFicha);
    });
}
