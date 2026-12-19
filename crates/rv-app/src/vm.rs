//! Ponte com a UI: converte as mensagens do controlador em structs do Slint.
//! Roda SOMENTE na thread do laço de eventos (é ali que os `ModelRc` e `SharedString` vivem).
use std::sync::Arc;
use std::sync::atomic::Ordering;

use chrono::TimeZone;
use rv_core::audio::{ConferenceMode, EqGraph, OutputPreset};
use rv_core::caps::Capabilities as CapsCore;
use rv_core::config::{Config, ThemeMode};
use rv_core::power::PowerProfile as PerfilCore;
use rv_core::thermal::CPU_PACKAGE_LABEL;
use rv_core::usbc::{ChargerMode as ModoUsbc, ChargerVerdict};
use rv_dbus::{DiagStatus, SsdDevice};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::controller::Visibilidade;
use crate::convert::{self, Idioma, SerieTexto, minutos_viagem};
use crate::convert::{Ponto, serie};
use crate::model::{
    Acao, AudioVivo, DiagVivo, EstadoAcao, EstadoHelper, HistoricoVivo, Janela, MsgUi, SsdVivo,
    Tipo, Vivo,
};
use crate::{
    ActionStates, ActionStatus, AppState, AppWindow, AudioPresetVm, AudioVm, BatteryVm,
    Capabilities, ChargeState, ChargerLevel, ChargerMode, ChargerVm, ConferenceVm, DevicesVm,
    DiagCardVm, DiagDetailVm, DiagStatusVm, HelperState, HelperVm, HistoryVm, PowerProfile,
    PowerVm, RuleAction, RuleActionVm, RuleCondition, RuleConditionVm, RuleVm, SensorVm, SeriesVm,
    SettingsVm, SsdDeviceVm, SsdSmartVm, SystemVm, Theme, ThemeMode as UiTema, ToastKind, TravelVm,
    UserProfileVm,
};

/// Recursos compartilhados com a thread da UI (fechar para a bandeja, visibilidade).
#[derive(Clone)]
pub struct Contexto {
    pub visibilidade: Arc<Visibilidade>,
    /// Há bandeja (host SNI) ativa.
    pub bandeja_ativa: Arc<std::sync::atomic::AtomicBool>,
    /// Configuração "fechar a janela mantém na bandeja".
    pub fechar_na_bandeja: Arc<std::sync::atomic::AtomicBool>,
}

/// Quantas leituras completas chegaram à UI (usado pela captura para saber que há dados).
static VIVOS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn vivos_aplicados() -> usize {
    VIVOS.load(Ordering::Relaxed)
}

pub fn aplicar(ui: &AppWindow, msg: MsgUi, ctx: &Contexto) {
    match msg {
        MsgUi::Vivo(v) => {
            aplicar_vivo(ui, &v);
            VIVOS.fetch_add(1, Ordering::Relaxed);
        }
        MsgUi::Regras(regras) => {
            let itens: Vec<RuleVm> = regras
                .iter()
                .map(|r| regra_vm(&convert::regra_para_ui(r)))
                .collect();
            ui.global::<AppState>()
                .set_rules(ModelRc::new(VecModel::from(itens)));
        }
        MsgUi::Perfis { perfis, ativo } => {
            let itens: Vec<UserProfileVm> = perfis
                .iter()
                .map(|p| {
                    let ativo_agora = ativo.as_deref() == Some(p.id.as_str());
                    perfil_vm(&convert::perfil_para_ui(p, ativo_agora))
                })
                .collect();
            ui.global::<AppState>()
                .set_profiles(ModelRc::new(VecModel::from(itens)));
        }
        MsgUi::Config(cfg, idioma) => aplicar_config(ui, &cfg, idioma, ctx),
        MsgUi::Historico(h) => ui.global::<AppState>().set_history(historico_vm(&h)),
        MsgUi::Toast(tipo, texto) => toast(ui, tipo, &texto),
        MsgUi::Janela(j) => aplicar_janela(ui, j, ctx),
        MsgUi::Diag(d) => aplicar_diag(ui, &d),
        MsgUi::Ssd(s) => aplicar_ssd(ui, &s),
        MsgUi::Audio(a) => aplicar_audio(ui, &a),
    }
}

/// Ordem dos cartões do Hardware Scan (o "Completo" por último).
const TESTES_DIAG: [&str; 8] = [
    "memory", "disk", "battery", "cpu", "thermal", "wireless", "firmware", "full",
];

fn estado_diag(s: DiagStatus) -> DiagStatusVm {
    match s {
        DiagStatus::Pass => DiagStatusVm::Pass,
        DiagStatus::Warning => DiagStatusVm::Warning,
        DiagStatus::Fail => DiagStatusVm::Fail,
        DiagStatus::Skipped => DiagStatusVm::Skipped,
        DiagStatus::Cancelled => DiagStatusVm::Cancelled,
    }
}

/// Data e hora locais de um instante UNIX ("dd/mm/aaaa HH:MM").
fn data_local(ts: i64) -> String {
    chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%d/%m/%Y %H:%M").to_string())
        .unwrap_or_default()
}

/// Dia e mês curtos para o eixo do gráfico ("dd/mm").
fn dia_curto(ts: i64) -> String {
    chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%d/%m").to_string())
        .unwrap_or_default()
}

fn aplicar_diag(ui: &AppWindow, d: &DiagVivo) {
    let cartoes: Vec<DiagCardVm> = TESTES_DIAG
        .iter()
        .map(|chave| {
            let r = d.resultados.get(*chave);
            let rodando = d.rodando.get(*chave);
            let detalhes: Vec<DiagDetailVm> = r
                .map(|r| {
                    r.details
                        .iter()
                        .map(|x| DiagDetailVm {
                            label: SharedString::from(x.label.as_str()),
                            value: SharedString::from(x.value.as_str()),
                            status: estado_diag(x.status),
                        })
                        .collect()
                })
                .unwrap_or_default();
            DiagCardVm {
                kind: SharedString::from(*chave),
                status: r.map_or(DiagStatusVm::None, |r| estado_diag(r.status)),
                summary: SharedString::from(r.map_or("", |r| r.summary.as_str())),
                last_run: SharedString::from(
                    r.map(|r| data_local(r.finished as i64)).unwrap_or_default(),
                ),
                details: ModelRc::new(VecModel::from(detalhes)),
                running: rodando.is_some(),
                percent: rodando.map_or(0, |(p, _)| i32::from(*p)),
                progress: SharedString::from(rodando.map_or("", |(_, m)| m.as_str())),
            }
        })
        .collect();
    ui.global::<AppState>()
        .set_diag(ModelRc::new(VecModel::from(cartoes)));
}

/// Tamanho em GB ou TB (decimal), com vírgula em pt-BR.
fn tamanho_texto(bytes: u64, idioma: Idioma) -> String {
    let (valor, unidade) = if bytes >= 1_000_000_000_000 {
        (bytes as f64 / 1e12, "TB")
    } else {
        (bytes as f64 / 1e9, "GB")
    };
    let texto = if unidade == "GB" && valor < 100.0 {
        format!("{valor:.1} {unidade}")
    } else {
        format!("{valor:.0} {unidade}")
    };
    match idioma {
        Idioma::PtBr => texto.replace('.', ","),
        Idioma::En => texto,
    }
}

fn ssd_dispositivo_vm(d: &SsdDevice, idioma: Idioma) -> SsdDeviceVm {
    let inteiro = |v: Option<u64>| v.map_or(-1, |x| x.min(i32::MAX as u64) as i32);
    SsdDeviceVm {
        device: SharedString::from(d.device.as_str()),
        model: SharedString::from(d.model.as_str()),
        protocol: SharedString::from(d.protocol.as_str()),
        capacity: SharedString::from(
            d.capacity_bytes
                .map(|b| tamanho_texto(b, idioma))
                .unwrap_or_default(),
        ),
        wear_percent: d.percentage_used.map_or(-1, |v| v.min(255) as i32),
        spare_percent: d.available_spare.map_or(-1, |v| v.min(255) as i32),
        spare_threshold: d
            .available_spare_threshold
            .map_or(-1, |v| v.min(255) as i32),
        written: SharedString::from(
            d.data_written_bytes
                .map(|b| tamanho_texto(b, idioma))
                .unwrap_or_default(),
        ),
        read: SharedString::from(
            d.data_read_bytes
                .map(|b| tamanho_texto(b, idioma))
                .unwrap_or_default(),
        ),
        power_on_hours: inteiro(d.power_on_hours),
        power_cycles: inteiro(d.power_cycles),
        unsafe_shutdowns: inteiro(d.unsafe_shutdowns),
        media_errors: inteiro(d.media_errors),
        temperature: d.temperature_c.unwrap_or(-1.0),
        smart: match d.smart_passed {
            Some(true) => SsdSmartVm::Ok,
            Some(false) => SsdSmartVm::Fail,
            None => SsdSmartVm::Unknown,
        },
        error: SharedString::from(d.error.clone().unwrap_or_default()),
    }
}

fn aplicar_ssd(ui: &AppWindow, s: &SsdVivo) {
    let app = ui.global::<AppState>();
    let idioma = s.idioma;
    let dispositivos: Vec<SsdDeviceVm> = s
        .saude
        .as_ref()
        .map(|h| {
            h.devices
                .iter()
                .map(|d| ssd_dispositivo_vm(d, idioma))
                .collect()
        })
        .unwrap_or_default();
    app.set_ssd_devices(ModelRc::new(VecModel::from(dispositivos)));
    app.set_ssd_notice(SharedString::from(s.aviso.as_str()));

    // Desgaste ao longo dos dias e GB gravados por dia (diferença entre dias consecutivos).
    let desgaste: Vec<Ponto> = s
        .tendencia
        .iter()
        .filter_map(|p| p.percentage_used.map(|v| (p.day * 86_400, f64::from(v))))
        .collect();
    let mut gravado: Vec<Ponto> = Vec::new();
    let mut anterior: Option<(i64, u64)> = None;
    for p in &s.tendencia {
        let Some(atual) = p.data_written_bytes else {
            continue;
        };
        if let Some((_, antes)) = anterior {
            let delta = atual.saturating_sub(antes) as f64 / 1e9;
            gravado.push((p.day * 86_400, delta));
        }
        anterior = Some((p.day, atual));
    }
    let max_desgaste = desgaste.iter().map(|p| p.1).fold(100.0_f64, f64::max);
    let max_gravado = gravado.iter().map(|p| p.1).fold(1.0_f64, f64::max);
    app.set_ssd_wear_series(serie_vm(&serie(
        &desgaste,
        0.0,
        max_desgaste,
        " %",
        dia_curto,
    )));
    app.set_ssd_written_series(serie_vm(&serie(
        &gravado,
        0.0,
        max_gravado,
        " GB",
        dia_curto,
    )));
}

/// Estado do áudio: predefinição, EQ (curva efetiva) e microfone.
fn aplicar_audio(ui: &AppWindow, a: &AudioVivo) {
    let cfg = &a.config;
    let st = a.status.clone().unwrap_or_default();
    let preset = match cfg.output.preset {
        OutputPreset::Off => AudioPresetVm::Off,
        OutputPreset::Dynamic => AudioPresetVm::Dynamic,
        OutputPreset::Movie => AudioPresetVm::Movie,
        OutputPreset::Music => AudioPresetVm::Music,
        OutputPreset::Voice => AudioPresetVm::Voice,
        OutputPreset::LaptopSpeakers => AudioPresetVm::LaptopSpeakers,
        OutputPreset::Custom => AudioPresetVm::Custom,
    };
    let conferencia = match cfg.input.mode {
        ConferenceMode::Normal => ConferenceVm::Normal,
        ConferenceMode::OnlyMyVoice => ConferenceVm::OnlyMyVoice,
        ConferenceMode::RoomManyVoices => ConferenceVm::RoomManyVoices,
        ConferenceMode::Custom => ConferenceVm::Custom,
    };
    // A curva mostrada é a da predefinição; no personalizado, a própria.
    let ganhos: Vec<f32> = EqGraph::for_preset(cfg.output.preset, &cfg.output.custom_gains_db)
        .map(|g| g.gains_db.to_vec())
        .unwrap_or_else(|| cfg.output.custom_gains_db.to_vec());
    ui.global::<AppState>().set_audio(AudioVm {
        output_enabled: cfg.output.preset != OutputPreset::Off,
        preset,
        eq_gains: ModelRc::new(VecModel::from(ganhos)),
        noise_suppression: cfg.input.noise_suppression,
        conference: conferencia,
        pipewire_running: st.pipewire_running,
        engine_running: st.engine_running,
        output_running: st.output_running,
        input_running: st.input_running,
        output_target: SharedString::from(st.output_target.clone().unwrap_or_default()),
        input_target: SharedString::from(st.input_target.clone().unwrap_or_default()),
        error: SharedString::from(a.erro.as_str()),
        applying: a.aplicando,
    });
}

fn tipo_toast(t: Tipo) -> ToastKind {
    match t {
        Tipo::Sucesso => ToastKind::Success,
        Tipo::Erro => ToastKind::Error,
    }
}

fn toast(ui: &AppWindow, tipo: Tipo, texto: &str) {
    let app = ui.global::<AppState>();
    app.set_toast_message(SharedString::from(texto));
    app.set_toast_kind(tipo_toast(tipo));
    app.set_toast_serial(app.get_toast_serial() + 1);
}

fn aplicar_janela(ui: &AppWindow, j: Janela, ctx: &Contexto) {
    let visivel = ctx.visibilidade.visivel.load(Ordering::Relaxed);
    match j {
        Janela::Mostrar => mostrar(ui, true, ctx),
        Janela::Alternar => mostrar(ui, !visivel, ctx),
        Janela::Sair => {
            let _ = slint::quit_event_loop();
        }
    }
}

fn mostrar(ui: &AppWindow, mostrar: bool, ctx: &Contexto) {
    if mostrar {
        let _ = ui.show();
    } else {
        let _ = ui.hide();
    }
    ctx.visibilidade.visivel.store(mostrar, Ordering::Relaxed);
    ctx.visibilidade.acordar.notify_one();
}

fn aplicar_config(ui: &AppWindow, cfg: &Config, idioma: Idioma, ctx: &Contexto) {
    let tema = match cfg.theme {
        ThemeMode::System => UiTema::System,
        ThemeMode::Light => UiTema::Light,
        ThemeMode::Dark => UiTema::Dark,
    };
    ui.global::<Theme>().set_mode(tema);
    // A seleção de idioma precisa do contexto Slint: só funciona depois de criar a janela.
    let _ = slint::select_bundled_translation(idioma.codigo_slint());
    ctx.fechar_na_bandeja
        .store(cfg.close_to_tray, Ordering::Relaxed);

    let n = &cfg.notifications;
    let ajustes = SettingsVm {
        theme: SharedString::from(match cfg.theme {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }),
        language: SharedString::from(match cfg.language.as_str() {
            "pt_BR" => "pt-BR",
            "en" => "en",
            _ => "system",
        }),
        advanced: cfg.advanced_mode,
        start_minimized: cfg.start_minimized_to_tray,
        close_to_tray: cfg.close_to_tray,
        refresh_visible_s: cfg.poll_visible_secs as i32,
        refresh_hidden_s: cfg.poll_hidden_secs as i32,
        history_days: cfg.history_retention_days as i32,
        notify_enabled: n.enabled,
        notify_low_battery: i32::from(n.battery_low_percent),
        notify_high_temp: n.temp_high_celsius.round() as i32,
        notify_weak_charger: n.weak_charger_below_w.round() as i32,
        notify_cycles: n.cycles_warn_above as i32,
    };
    ui.global::<AppState>().set_settings(ajustes);
}

/// Potência com uma casa decimal e o separador do idioma (vírgula em pt-BR).
fn watts_texto(w: f32, idioma: Idioma) -> String {
    let texto = format!("{w:.1}");
    match idioma {
        Idioma::PtBr => texto.replace('.', ","),
        Idioma::En => texto,
    }
}

fn aplicar_vivo(ui: &AppWindow, v: &Vivo) {
    let app = ui.global::<AppState>();
    let caps = &v.caps;
    let c = caps_vm(caps, v.wifi);
    app.set_caps(c);
    app.set_helper(helper_vm(v));

    let bateria = v.snapshot.battery.as_ref();
    let agora = agora_unix();
    let viagem = v.helper.viagem_ate;
    let travel = TravelVm {
        active: viagem != 0,
        until_full: viagem == u64::MAX,
        minutes_left: if viagem == 0 || viagem == u64::MAX {
            -1
        } else {
            minutos_viagem(viagem, agora)
        },
    };
    let conservacao = match bateria.and_then(|b| b.charge_type.as_deref()) {
        Some(modo) => modo == "Long_Life",
        None => bateria.and_then(|b| b.conservation_mode).unwrap_or(false),
    };
    let limite = v.limite_carga.map_or(100, i32::from);
    app.set_battery(match bateria {
        Some(b) => BatteryVm {
            charge_limit: limite,
            percent: b.percent.round() as i32,
            state: estado_bateria(b.status),
            minutes_remaining: b.time_remaining_min.map_or(-1, |m| m as i32),
            health_percent: b.health_percent,
            cycles: b.cycle_count.map_or(-1, |c| c as i32),
            energy_now_wh: b.energy_now_wh,
            energy_full_wh: b.energy_full_wh,
            energy_design_wh: b.energy_full_design_wh,
            power_w: b.power_w.abs(),
            voltage_v: b.voltage_v,
            technology: SharedString::from(b.technology.as_str()),
            manufacturer: SharedString::from(b.manufacturer.as_str()),
            model: SharedString::from(b.model.as_str()),
            serial: SharedString::from(b.serial.as_str()),
            charge_mode: SharedString::from(b.charge_type.clone().unwrap_or_default()),
            conservation_on: conservacao,
            travel,
        },
        None => BatteryVm {
            charge_limit: limite,
            state: ChargeState::Unknown,
            minutes_remaining: -1,
            cycles: -1,
            charge_mode: SharedString::default(),
            travel,
            ..Default::default()
        },
    });

    let carregador = &v.snapshot.charger;
    app.set_charger(ChargerVm {
        connected: carregador.connected,
        port: SharedString::from(carregador.port.clone().unwrap_or_default()),
        mode: match carregador.mode {
            ModoUsbc::UsbPd => ChargerMode::UsbPd,
            ModoUsbc::Usb3A => ChargerMode::Usb3a,
            ModoUsbc::Usb15A => ChargerMode::Usb15a,
            ModoUsbc::UsbDefault => ChargerMode::UsbDefault,
            ModoUsbc::Unknown => ChargerMode::Unknown,
        },
        level: match carregador.verdict {
            ChargerVerdict::None => ChargerLevel::None,
            ChargerVerdict::Weak => ChargerLevel::Weak,
            ChargerVerdict::Ok => ChargerLevel::Ok,
            ChargerVerdict::Unknown => ChargerLevel::Unknown,
        },
        charging: carregador.charging_power_w.is_some(),
        conservation: carregador.conservation,
        charge_text: SharedString::from(
            carregador
                .charging_power_w
                .map(|w| watts_texto(w, v.idioma))
                .unwrap_or_default(),
        ),
        battery_text: SharedString::from(watts_texto(carregador.battery_power_w, v.idioma)),
    });

    let snap = &v.snapshot;
    let cpu = &snap.cpu;
    app.set_power(PowerVm {
        profile: match v.perfil {
            Some(PerfilCore::PowerSaver) => PowerProfile::Economy,
            Some(PerfilCore::Performance) => PowerProfile::Performance,
            _ => PowerProfile::Balanced,
        },
        epp: SharedString::from(cpu.epp.clone().unwrap_or_default()),
        epp_options: ModelRc::new(VecModel::from(
            cpu.epp_available
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect::<Vec<_>>(),
        )),
        turbo_on: cpu.no_turbo.is_some_and(|nt| !nt),
        perf_cap_percent: i32::from(cpu.max_perf_pct.unwrap_or(100)),
    });

    let d = &v.dispositivos;
    let brilho = snap
        .display
        .as_ref()
        .filter(|b| b.max > 0)
        .map_or(0, |b| (b.current * 100 / b.max).min(100) as i32);
    app.set_devices(DevicesVm {
        fn_lock: d.fn_lock.unwrap_or(false),
        camera_on: d.camera.unwrap_or(false),
        usb_charging_on: d.usb_charging.unwrap_or(false),
        fan_mode_value: d.fan_mode.map_or(-1, i32::from),
        flip_to_boot_on: caps
            .flip_to_boot
            .as_ref()
            .is_some_and(|f| f.enabled == Some(true)),
        kbd_backlight: snap.kbd.as_ref().map_or(0, |k| k.current as i32),
        kbd_backlight_max: snap.kbd.as_ref().map_or(0, |k| k.max as i32),
        brightness_percent: brilho,
        mic_mute_led_on: d.mic_mute_led.unwrap_or(false),
    });

    let sistema = &v.sistema;
    let versao_helper = if v.helper.estado == EstadoHelper::Ok || !v.helper.versao.is_empty() {
        v.helper.versao.clone()
    } else {
        String::new()
    };
    app.set_system(SystemVm {
        model: SharedString::from(if sistema.product_version.is_empty() {
            sistema.product_name.as_str()
        } else {
            sistema.product_version.as_str()
        }),
        bios_version: SharedString::from(sistema.bios_version.as_str()),
        cpu: SharedString::from(sistema.cpu_model.as_str()),
        memory: SharedString::from(format!(
            "{} GB",
            (sistema.memory_total_mb as f64 / 1024.0).round() as u64
        )),
        disks: ModelRc::new(VecModel::from(
            sistema
                .disks
                .iter()
                .map(|d| {
                    SharedString::from(format!("{} {} · {:.0} GB", d.name, d.model, d.size_gb))
                })
                .collect::<Vec<_>>(),
        )),
        kernel: SharedString::from(sistema.kernel.as_str()),
        os: SharedString::from(sistema.os_pretty_name.as_str()),
        hostname: SharedString::from(sistema.hostname.as_str()),
        app_version: SharedString::from(env!("CARGO_PKG_VERSION")),
        helper_version: SharedString::from(versao_helper),
    });

    let mut sensores: Vec<SensorVm> = snap
        .sensors
        .iter()
        .map(|s| SensorVm {
            name: SharedString::from(s.label.as_str()),
            celsius: s.celsius,
            valid: true,
        })
        .collect();
    // O Início usa o primeiro sensor como temperatura principal: o pacote da CPU vai na frente.
    if let Some(i) = sensores.iter().position(|s| s.name == CPU_PACKAGE_LABEL) {
        let cpu = sensores.remove(i);
        sensores.insert(0, cpu);
    }
    if sensores.is_empty() {
        sensores.push(SensorVm {
            name: SharedString::from("CPU"),
            celsius: 0.0,
            valid: false,
        });
    }
    app.set_sensors(ModelRc::new(VecModel::from(sensores)));

    app.set_actions(acoes_vm(&v.acoes));
}

fn helper_vm(v: &Vivo) -> HelperVm {
    HelperVm {
        version: SharedString::from(v.helper.versao.as_str()),
        state: match v.helper.estado {
            EstadoHelper::Ok => HelperState::Ok,
            EstadoHelper::Ausente => HelperState::Missing,
            EstadoHelper::Desatualizado => HelperState::Outdated,
            EstadoHelper::Erro => HelperState::Error,
        },
        message: SharedString::from(v.helper.mensagem.as_str()),
    }
}

fn caps_vm(c: &CapsCore, wifi: bool) -> Capabilities {
    Capabilities {
        charge_type_selector: !c.charge_types.is_empty(),
        conservation_toggle: c.conservation_mode,
        platform_profile: !c.platform_profiles.is_empty(),
        power_profiles_daemon: c.power_profiles_daemon,
        epp: !c.cpu_epp.is_empty(),
        turbo: c.intel_pstate,
        perf_cap: c.intel_pstate,
        fn_lock: c.fn_lock,
        camera: c.camera_power,
        usb_charging: c.usb_charging,
        fan_mode: c.fan_mode,
        flip_to_boot: c.flip_to_boot.is_some(),
        kbd_backlight: c.kbd_backlight,
        brightness: c.display_backlight.is_some(),
        mic_mute_led: c.micmute_led,
        charger_ucsi: c.usbc_ports > 0 || c.typec_ports > 0,
        wifi,
    }
}

fn estado_bateria(s: rv_core::battery::ChargeStatus) -> ChargeState {
    use rv_core::battery::ChargeStatus as S;
    match s {
        S::Charging => ChargeState::Charging,
        S::Discharging => ChargeState::Discharging,
        S::Full => ChargeState::Full,
        S::NotCharging => ChargeState::NotCharging,
        S::Unknown => ChargeState::Unknown,
    }
}

fn estado_acao(e: &EstadoAcao) -> ActionStatus {
    ActionStatus {
        busy: e.busy,
        error: SharedString::from(e.erro.as_str()),
    }
}

fn acoes_vm(v: &[EstadoAcao]) -> ActionStates {
    let por = |a: Acao| v.get(a.indice()).map(estado_acao).unwrap_or_default();
    ActionStates {
        charge_mode: por(Acao::ChargeMode),
        conservation: por(Acao::Conservation),
        travel: por(Acao::Travel),
        power_profile: por(Acao::PowerProfile),
        epp: por(Acao::Epp),
        turbo: por(Acao::Turbo),
        perf_cap: por(Acao::PerfCap),
        fn_lock: por(Acao::FnLock),
        camera: por(Acao::Camera),
        usb_charging: por(Acao::UsbCharging),
        kbd_backlight: por(Acao::KbdBacklight),
        brightness: por(Acao::Brightness),
        rule_save: por(Acao::RuleSave),
        profile_save: por(Acao::ProfileSave),
        settings: por(Acao::Settings),
        fan_mode: por(Acao::FanMode),
        fan_clean: por(Acao::FanClean),
        charge_limit: por(Acao::ChargeLimit),
        flip_to_boot: por(Acao::FlipToBoot),
    }
}

fn serie_vm(s: &SerieTexto) -> SeriesVm {
    SeriesVm {
        has_data: s.tem_dados,
        line_commands: SharedString::from(s.linha.as_str()),
        area_commands: SharedString::from(s.area.as_str()),
        top_label: SharedString::from(s.topo.as_str()),
        mid_label: SharedString::from(s.meio.as_str()),
        bottom_label: SharedString::from(s.base.as_str()),
        start_label: SharedString::from(s.inicio.as_str()),
        end_label: SharedString::from(s.fim.as_str()),
        last_value: SharedString::from(s.ultimo.as_str()),
    }
}

fn historico_vm(h: &HistoricoVivo) -> HistoryVm {
    HistoryVm {
        range: SharedString::from(h.faixa.as_str()),
        battery: serie_vm(&h.bateria),
        power: serie_vm(&h.potencia),
        temperature: serie_vm(&h.temperatura),
        health: serie_vm(&h.saude),
        samples: h.amostras,
    }
}

fn condicao_kind(s: &str) -> RuleCondition {
    match s {
        "on-ac" => RuleCondition::OnAc,
        "on-battery" => RuleCondition::OnBattery,
        "battery-below" => RuleCondition::BatteryBelow,
        "battery-above" => RuleCondition::BatteryAbove,
        "wifi-same" => RuleCondition::WifiSame,
        "wifi-different" => RuleCondition::WifiDifferent,
        "cpu-above" => RuleCondition::CpuAbove,
        _ => RuleCondition::None,
    }
}

fn acao_kind(s: &str) -> RuleAction {
    match s {
        "set-profile" => RuleAction::SetProfile,
        "apply-profile" => RuleAction::ApplyProfile,
        "set-setting" => RuleAction::SetSetting,
        "notify" => RuleAction::Notify,
        _ => RuleAction::None,
    }
}

fn regra_vm(r: &convert::RegraUi) -> RuleVm {
    let cond = |c: &convert::CondUi| RuleConditionVm {
        kind: condicao_kind(&c.kind),
        number: c.number,
        text: SharedString::from(c.text.as_str()),
    };
    RuleVm {
        id: SharedString::from(r.id.as_str()),
        name: SharedString::from(r.name.as_str()),
        enabled: r.enabled,
        cond_a: cond(&r.cond_a),
        cond_b: cond(&r.cond_b),
        action: RuleActionVm {
            kind: acao_kind(&r.acao.kind),
            text: SharedString::from(r.acao.text.as_str()),
            value: SharedString::from(r.acao.value.as_str()),
        },
    }
}

fn perfil_vm(p: &convert::PerfilUi) -> UserProfileVm {
    UserProfileVm {
        id: SharedString::from(p.id.as_str()),
        name: SharedString::from(p.name.as_str()),
        icon: SharedString::from(p.icon.as_str()),
        power: match p.power {
            PerfilCore::PowerSaver => PowerProfile::Economy,
            PerfilCore::Balanced => PowerProfile::Balanced,
            PerfilCore::Performance => PowerProfile::Performance,
        },
        brightness_percent: p.brilho,
        backlight: p.backlight,
        fn_lock: p.fn_lock,
        epp: SharedString::from(p.epp.as_str()),
        active: p.active,
    }
}

/// Converte a regra que a UI montou (struct Slint) em `RegraUi`, sem tipos Slint.
pub fn regra_de_vm(r: &RuleVm) -> convert::RegraUi {
    let cond = |c: &RuleConditionVm| convert::CondUi {
        kind: condicao_nome(c.kind).into(),
        number: c.number,
        text: c.text.to_string(),
    };
    convert::RegraUi {
        id: r.id.to_string(),
        name: r.name.to_string(),
        enabled: r.enabled,
        cond_a: cond(&r.cond_a),
        cond_b: cond(&r.cond_b),
        acao: convert::AcaoUi {
            kind: acao_nome(r.action.kind).into(),
            text: r.action.text.to_string(),
            value: r.action.value.to_string(),
        },
    }
}

fn condicao_nome(k: RuleCondition) -> &'static str {
    match k {
        RuleCondition::None => "none",
        RuleCondition::OnAc => "on-ac",
        RuleCondition::OnBattery => "on-battery",
        RuleCondition::BatteryBelow => "battery-below",
        RuleCondition::BatteryAbove => "battery-above",
        RuleCondition::WifiSame => "wifi-same",
        RuleCondition::WifiDifferent => "wifi-different",
        RuleCondition::CpuAbove => "cpu-above",
    }
}

fn acao_nome(k: RuleAction) -> &'static str {
    match k {
        RuleAction::None => "none",
        RuleAction::SetProfile => "set-profile",
        RuleAction::SetSetting => "set-setting",
        RuleAction::ApplyProfile => "apply-profile",
        RuleAction::Notify => "notify",
    }
}

/// Converte o perfil que a UI montou em `PerfilUi`.
pub fn perfil_de_vm(p: &UserProfileVm) -> convert::PerfilUi {
    convert::PerfilUi {
        id: p.id.to_string(),
        name: p.name.to_string(),
        icon: p.icon.to_string(),
        power: match p.power {
            PowerProfile::Economy => PerfilCore::PowerSaver,
            PowerProfile::Balanced => PerfilCore::Balanced,
            PowerProfile::Performance => PerfilCore::Performance,
        },
        brilho: p.brightness_percent,
        backlight: p.backlight,
        fn_lock: p.fn_lock,
        epp: p.epp.to_string(),
        active: p.active,
    }
}

fn agora_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
