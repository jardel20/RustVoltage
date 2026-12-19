#![allow(clippy::collapsible_if)] // demo descartável: a forma dos callbacks segue o original
//! DEMO da UI com dados falsos (`rustvoltage --demo`). Não lê o sistema nem grava nada.
//!
//! Variáveis de ambiente (apenas para a demo):
//!   RV_DEMO_STATE  = degraded: helper ausente, capacidades desligadas, regras vazias
//!   (RV_DEMO_PAGE, RV_DEMO_THEME, RV_DEMO_LANG e RV_DEMO_SHOT valem também no app real; ver shot.rs)
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use slint::{Model, ModelRc, SharedString, VecModel};

use crate::shot;
use crate::*;

// ---------- Dados simulados ----------

fn texto(s: &str) -> SharedString {
    SharedString::from(s)
}

// Gera uma série determinística (sem dependências de rand).
fn serie_sintetica(n: usize, seed: u32, base: f32, amp: f32, ruido: f32) -> Vec<f32> {
    let mut estado = seed.wrapping_mul(2654435761).wrapping_add(1);
    (0..n)
        .map(|i| {
            estado = estado.wrapping_mul(1664525).wrapping_add(1013904223);
            let r = (estado >> 8) as f32 / 16_777_216.0 - 0.5;
            base + amp * (i as f32 / 17.0).sin() + ruido * r
        })
        .collect()
}

// Converte pontos em caminhos SVG num viewbox 1000 x 1000 (y cresce para baixo).
fn serie(pontos: &[f32], vmin: f32, vmax: f32, sufixo: &str, inicio: &str, fim: &str) -> SeriesVm {
    if pontos.len() < 2 {
        return SeriesVm {
            has_data: false,
            ..Default::default()
        };
    }
    let n = pontos.len();
    let mut linha = String::new();
    for (i, v) in pontos.iter().enumerate() {
        let x = i as f32 / (n - 1) as f32 * 1000.0;
        let t = ((v - vmin) / (vmax - vmin)).clamp(0.0, 1.0);
        let y = 1000.0 - t * 1000.0;
        let cmd = if i == 0 { "M" } else { "L" };
        linha.push_str(&format!("{cmd} {x:.1} {y:.1} "));
    }
    let area = format!("{linha}L 1000 1000 L 0 1000 Z");
    let ultimo = pontos[n - 1];
    SeriesVm {
        has_data: true,
        line_commands: texto(linha.trim_end()),
        area_commands: texto(&area),
        top_label: texto(&format!("{vmax:.0}{sufixo}")),
        mid_label: texto(&format!("{:.0}{sufixo}", (vmax + vmin) / 2.0)),
        bottom_label: texto(&format!("{vmin:.0}{sufixo}")),
        start_label: texto(inicio),
        end_label: texto(fim),
        last_value: texto(&format!("{ultimo:.0}{sufixo}")),
    }
}

fn dados_historico(faixa: &str) -> HistoryVm {
    let n = match faixa {
        "7d" => 168,
        "30d" => 120,
        _ => 200,
    };
    let (inicio, fim) = match faixa {
        "7d" => ("12/12 00:00", "18/12 21:00"),
        "30d" => ("19/11 00:00", "18/12 21:00"),
        _ => ("17/12 22:00", "18/12 21:00"),
    };
    let bateria = serie_sintetica(n, 1, 70.0, 12.0, 4.0)
        .iter()
        .map(|v| v.clamp(0.0, 100.0))
        .collect::<Vec<_>>();
    let potencia = serie_sintetica(n, 2, 12.0, 6.0, 5.0)
        .iter()
        .map(|v| v.clamp(4.0, 30.0))
        .collect::<Vec<_>>();
    let temp = serie_sintetica(n, 3, 52.0, 9.0, 8.0)
        .iter()
        .map(|v| v.clamp(35.0, 85.0))
        .collect::<Vec<_>>();
    let saude = serie_sintetica(n.min(30), 4, 97.0, 0.6, 0.4)
        .iter()
        .map(|v| v.clamp(90.0, 100.0))
        .collect::<Vec<_>>();
    HistoryVm {
        range: texto(faixa),
        battery: serie(&bateria, 0.0, 100.0, " %", inicio, fim),
        power: serie(&potencia, 0.0, 30.0, " W", inicio, fim),
        temperature: serie(&temp, 30.0, 90.0, " °C", inicio, fim),
        health: serie(&saude, 90.0, 100.0, " %", "01/12", "18/12"),
        samples: n as i32,
    }
}

fn regra(id: &str, nome: &str, a: RuleConditionVm, action: RuleActionVm) -> RuleVm {
    RuleVm {
        id: texto(id),
        name: texto(nome),
        enabled: true,
        cond_a: a,
        cond_b: RuleConditionVm {
            kind: RuleCondition::None,
            number: 0.0,
            text: SharedString::default(),
        },
        action,
    }
}

fn condicao(kind: RuleCondition) -> RuleConditionVm {
    RuleConditionVm {
        kind,
        number: 0.0,
        text: SharedString::default(),
    }
}

fn acao_perfil(valor: &str) -> RuleActionVm {
    RuleActionVm {
        kind: RuleAction::SetProfile,
        text: SharedString::default(),
        value: texto(valor),
    }
}

fn perfil_usuario(
    id: &str,
    nome: &str,
    icone: &str,
    power: PowerProfile,
    brilho: i32,
    ativo: bool,
) -> UserProfileVm {
    UserProfileVm {
        id: texto(id),
        name: texto(nome),
        icon: texto(icone),
        power,
        brightness_percent: brilho,
        backlight: -1,
        fn_lock: -1,
        epp: SharedString::default(),
        active: ativo,
    }
}

fn configurar_demo(ui: &AppWindow, lang: &str) {
    let app = ui.global::<AppState>();

    app.set_caps(Capabilities {
        charge_type_selector: true,
        conservation_toggle: true,
        platform_profile: true,
        power_profiles_daemon: true,
        epp: true,
        turbo: true,
        perf_cap: true,
        fn_lock: true,
        camera: true,
        usb_charging: true,
        fan_mode: true,
        flip_to_boot: true,
        kbd_backlight: true,
        brightness: true,
        mic_mute_led: true,
        charger_ucsi: true,
        wifi: true,
    });

    app.set_helper(HelperVm {
        version: texto(env!("CARGO_PKG_VERSION")),
        state: HelperState::Ok,
        message: SharedString::default(),
    });

    app.set_battery(BatteryVm {
        percent: 80,
        state: ChargeState::NotCharging,
        minutes_remaining: -1,
        health_percent: 97.0,
        cycles: 34,
        energy_now_wh: 46.6,
        energy_full_wh: 58.2,
        energy_design_wh: 60.0,
        power_w: 6.5,
        voltage_v: 15.4,
        technology: texto("Li-poly"),
        manufacturer: texto("Demonstração"),
        model: texto("Bateria 83GM"),
        serial: texto("DEMO-0001"),
        charge_mode: texto("Long_Life"),
        charge_limit: 100,
        conservation_on: true,
        travel: TravelVm {
            active: false,
            until_full: false,
            minutes_left: -1,
        },
    });

    // Padrão da demo: na tomada, PD, sem carregar (conservação), como na máquina de referência.
    app.set_charger(ChargerVm {
        connected: true,
        port: texto("USB-C 1"),
        mode: ChargerMode::UsbPd,
        level: ChargerLevel::Ok,
        charging: false,
        conservation: true,
        charge_text: SharedString::default(),
        battery_text: texto("6,5"),
    });

    app.set_power(PowerVm {
        profile: PowerProfile::Balanced,
        epp: texto("balance_performance"),
        epp_options: ModelRc::new(VecModel::from(vec![
            texto("default"),
            texto("performance"),
            texto("balance_performance"),
            texto("balance_power"),
            texto("power"),
        ])),
        turbo_on: true,
        perf_cap_percent: 100,
    });

    app.set_devices(DevicesVm {
        fn_lock: false,
        camera_on: true,
        usb_charging_on: false,
        fan_mode_value: 1,
        flip_to_boot_on: false,
        kbd_backlight: 1,
        kbd_backlight_max: 2,
        brightness_percent: 62,
        mic_mute_led_on: false,
    });

    app.set_system(SystemVm {
        model: texto("Yoga Slim 7 14IMH9 (83GM)"),
        bios_version: texto("Versão de demonstração"),
        cpu: texto("Intel Core Ultra (demonstração)"),
        memory: texto("16 GB"),
        disks: ModelRc::new(VecModel::from(vec![texto("NVMe 512 GB")])),
        kernel: texto("6.12.0-demo"),
        os: texto("NixOS (demonstração)"),
        hostname: texto("yoga-slim"),
        app_version: texto(env!("CARGO_PKG_VERSION")),
        helper_version: texto(env!("CARGO_PKG_VERSION")),
    });

    app.set_sensors(ModelRc::new(VecModel::from(vec![
        SensorVm {
            name: texto("CPU (coretemp)"),
            celsius: 48.0,
            valid: true,
        },
        SensorVm {
            name: texto("NVMe"),
            celsius: 41.0,
            valid: true,
        },
    ])));

    app.set_history(dados_historico("24h"));

    let regras = Rc::new(VecModel::from(vec![
        regra(
            "r1",
            "Desempenho na tomada",
            condicao(RuleCondition::OnAc),
            acao_perfil("performance"),
        ),
        regra(
            "r2",
            "Economia na bateria",
            condicao(RuleCondition::OnBattery),
            acao_perfil("economy"),
        ),
    ]));
    app.set_rules(ModelRc::from(regras.clone()));

    let perfis = Rc::new(VecModel::from(vec![
        perfil_usuario("casa", "Casa", "house", PowerProfile::Balanced, -1, true),
        perfil_usuario(
            "viagem",
            "Viagem",
            "airplane",
            PowerProfile::Economy,
            40,
            false,
        ),
        perfil_usuario(
            "apresentacao",
            "Apresentação",
            "rocket",
            PowerProfile::Performance,
            100,
            false,
        ),
    ]));
    app.set_profiles(ModelRc::from(perfis.clone()));

    app.set_settings(SettingsVm {
        theme: texto("light"),
        language: texto(lang),
        // `RV_DEMO_ADVANCED=1` liga o modo avançado (EPP, turbo, teto), para capturas da tela Energia.
        advanced: std::env::var("RV_DEMO_ADVANCED").as_deref() == Ok("1"),
        start_minimized: false,
        close_to_tray: true,
        refresh_visible_s: 3,
        refresh_hidden_s: 60,
        history_days: 90,
        notify_enabled: true,
        notify_low_battery: 20,
        notify_high_temp: 85,
        notify_weak_charger: 45,
        notify_cycles: 300,
    });

    app.set_actions(ActionStates::default());
    configurar_demo_novas_telas(&app);

    // ---- Ações: alteram o estado simulado ----
    let w = ui.as_weak();
    app.on_page_selected(|_| {});
    app.on_refresh_now(|| {});
    app.on_helper_retry(|| {});

    let w2 = w.clone();
    app.on_set_charge_mode(move |modo| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut b = app.get_battery();
            b.charge_mode = modo.clone();
            b.conservation_on = modo == "Long_Life";
            app.set_battery(b);
            mostrar(&ui, &format!("Modo de carga: {modo}"), ToastKind::Success);
        }
    });

    let w2 = w.clone();
    app.on_set_conservation_mode(move |ligado| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut b = app.get_battery();
            b.conservation_on = ligado;
            app.set_battery(b);
        }
    });

    let w2 = w.clone();
    app.on_start_travel_mode(move |ate_encher, horas| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut b = app.get_battery();
            b.travel = TravelVm {
                active: true,
                until_full: ate_encher,
                minutes_left: if ate_encher { -1 } else { horas * 60 },
            };
            app.set_battery(b);
            mostrar(&ui, "Modo viagem ativado", ToastKind::Info);
        }
    });

    let w2 = w.clone();
    app.on_cancel_travel_mode(move || {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut b = app.get_battery();
            b.travel.active = false;
            app.set_battery(b);
        }
    });

    let w2 = w.clone();
    app.on_set_power_profile(move |p| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut pw = app.get_power();
            pw.profile = p;
            app.set_power(pw);
        }
    });

    let w2 = w.clone();
    app.on_set_epp(move |valor| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut pw = app.get_power();
            pw.epp = valor;
            app.set_power(pw);
        }
    });

    let w2 = w.clone();
    app.on_set_turbo(move |ligado| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut pw = app.get_power();
            pw.turbo_on = ligado;
            app.set_power(pw);
        }
    });

    let w2 = w.clone();
    app.on_set_perf_cap(move |v| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut pw = app.get_power();
            pw.perf_cap_percent = v;
            app.set_power(pw);
        }
    });

    let w2 = w.clone();
    app.on_set_fn_lock(move |ligado| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut d = app.get_devices();
            d.fn_lock = ligado;
            app.set_devices(d);
        }
    });

    let w2 = w.clone();
    app.on_set_camera(move |ligado| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut d = app.get_devices();
            d.camera_on = ligado;
            app.set_devices(d);
        }
    });

    let w2 = w.clone();
    app.on_set_usb_charging(move |ligado| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut d = app.get_devices();
            d.usb_charging_on = ligado;
            app.set_devices(d);
        }
    });

    let w2 = w.clone();
    app.on_set_kbd_backlight(move |v| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut d = app.get_devices();
            d.kbd_backlight = v;
            app.set_devices(d);
        }
    });

    let w2 = w.clone();
    app.on_set_brightness(move |v| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut d = app.get_devices();
            d.brightness_percent = v;
            app.set_devices(d);
        }
    });

    let w2 = w.clone();
    app.on_history_range_changed(move |faixa| {
        if let Some(ui) = w2.upgrade() {
            ui.global::<AppState>().set_history(dados_historico(&faixa));
        }
    });

    // Regras: salvar (id vazio = criar), excluir e alternar.
    let w2 = w.clone();
    let regras_ref = regras.clone();
    app.on_rule_save(move |mut r| {
        if let Some(ui) = w2.upgrade() {
            if r.id.is_empty() {
                r.id = texto(&format!("r{}", regras_ref.row_count() + 1));
                regras_ref.push(r.clone());
            } else if let Some(i) = (0..regras_ref.row_count()).find(|&i| {
                regras_ref
                    .row_data(i)
                    .map(|x| x.id == r.id)
                    .unwrap_or(false)
            }) {
                regras_ref.set_row_data(i, r.clone());
            }
            mostrar(&ui, "Regra salva", ToastKind::Success);
        }
    });

    let regras_ref = regras.clone();
    app.on_rule_delete(move |id| {
        if let Some(i) = (0..regras_ref.row_count())
            .find(|&i| regras_ref.row_data(i).map(|x| x.id == id).unwrap_or(false))
        {
            regras_ref.remove(i);
        }
    });

    let regras_ref = regras.clone();
    app.on_rule_set_enabled(move |id, ligado| {
        if let Some(i) = (0..regras_ref.row_count())
            .find(|&i| regras_ref.row_data(i).map(|x| x.id == id).unwrap_or(false))
        {
            if let Some(mut r) = regras_ref.row_data(i) {
                r.enabled = ligado;
                regras_ref.set_row_data(i, r);
            }
        }
    });

    // Perfis do usuário.
    let perfis_ref = perfis.clone();
    app.on_profile_save(move |mut p| {
        if p.id.is_empty() {
            p.id = texto(&format!("p{}", perfis_ref.row_count() + 1));
            perfis_ref.push(p);
        } else if let Some(i) = (0..perfis_ref.row_count()).find(|&i| {
            perfis_ref
                .row_data(i)
                .map(|x| x.id == p.id)
                .unwrap_or(false)
        }) {
            perfis_ref.set_row_data(i, p);
        }
    });

    let perfis_ref = perfis.clone();
    app.on_profile_delete(move |id| {
        if let Some(i) = (0..perfis_ref.row_count())
            .find(|&i| perfis_ref.row_data(i).map(|x| x.id == id).unwrap_or(false))
        {
            perfis_ref.remove(i);
        }
    });

    let perfis_ref = perfis.clone();
    app.on_profile_activate(move |id| {
        for i in 0..perfis_ref.row_count() {
            if let Some(mut p) = perfis_ref.row_data(i) {
                p.active = p.id == id;
                perfis_ref.set_row_data(i, p);
            }
        }
    });

    // Configurações.
    let w2 = w.clone();
    app.on_set_setting_text(move |chave, valor| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut s = app.get_settings();
            if chave == "theme" {
                s.theme = valor.clone();
                let modo = match valor.as_str() {
                    "light" => ThemeMode::Light,
                    "dark" => ThemeMode::Dark,
                    _ => ThemeMode::System,
                };
                ui.global::<Theme>().set_mode(modo);
            } else if chave == "language" {
                s.language = valor.clone();
                selecionar_idioma(&valor);
            }
            app.set_settings(s);
        }
    });

    let w2 = w.clone();
    app.on_set_setting_bool(move |chave, valor| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut s = app.get_settings();
            match chave.as_str() {
                "advanced" => s.advanced = valor,
                "start-minimized" => s.start_minimized = valor,
                "close-to-tray" => s.close_to_tray = valor,
                "notify-enabled" => s.notify_enabled = valor,
                _ => {}
            }
            app.set_settings(s);
        }
    });

    let w2 = w.clone();
    app.on_set_setting_int(move |chave, valor| {
        if let Some(ui) = w2.upgrade() {
            let app = ui.global::<AppState>();
            let mut s = app.get_settings();
            match chave.as_str() {
                "refresh-visible-s" => s.refresh_visible_s = valor,
                "refresh-hidden-s" => s.refresh_hidden_s = valor,
                "history-days" => s.history_days = valor,
                "notify-low-battery" => s.notify_low_battery = valor,
                "notify-high-temp" => s.notify_high_temp = valor,
                "notify-weak-charger" => s.notify_weak_charger = valor,
                "notify-cycles" => s.notify_cycles = valor,
                _ => {}
            }
            app.set_settings(s);
        }
    });

    let w2 = w.clone();
    app.on_copy_system_info(move || {
        if let Some(ui) = w2.upgrade() {
            mostrar(&ui, "Informações copiadas (demo)", ToastKind::Success);
        }
    });
}

// Escolhe o idioma embutido. "system" usa o locale do ambiente (LANG pt_* -> pt_BR, senão inglês).
// Precisa ser chamada depois de criar a janela (há contexto Slint).
fn selecionar_idioma(valor: &str) {
    let pt = match valor {
        "pt-BR" => true,
        "en" => false,
        _ => std::env::var("LANG")
            .map(|l| l.starts_with("pt"))
            .unwrap_or(false),
    };
    let _ = slint::select_bundled_translation(if pt { "pt_BR" } else { "" });
}

// Carregador e bateria da demo: `carregando`, `bateria` (fora da tomada) ou o padrão (na tomada,
// sem carregar). `degraded` mantém o padrão e aplica o carregador fraco em `aplicar_estado_degradado`.
fn aplicar_estado_carregador(ui: &AppWindow, estado: &str) {
    let app = ui.global::<AppState>();
    let mut carregador = app.get_charger();
    let mut b = app.get_battery();
    match estado {
        "carregando" => {
            carregador.connected = true;
            carregador.port = texto("USB-C 1");
            carregador.mode = ChargerMode::UsbPd;
            carregador.level = ChargerLevel::Ok;
            carregador.charging = true;
            carregador.conservation = false;
            carregador.charge_text = texto("23,4");
            b.state = ChargeState::Charging;
            b.power_w = 23.4;
            b.minutes_remaining = 74;
            b.conservation_on = false;
            b.charge_mode = texto("Standard");
        }
        "bateria" => {
            carregador.connected = false;
            carregador.port = SharedString::default();
            carregador.mode = ChargerMode::Unknown;
            carregador.level = ChargerLevel::None;
            carregador.charging = false;
            carregador.conservation = false;
            carregador.charge_text = SharedString::default();
            b.state = ChargeState::Discharging;
            b.power_w = 6.5;
            b.minutes_remaining = 192;
            b.conservation_on = false;
            b.charge_mode = texto("Standard");
        }
        _ => return,
    }
    carregador.battery_text = texto("6,5");
    app.set_charger(carregador);
    app.set_battery(b);
}

// Estado degradado: helper ausente, capacidades faltando, lista vazia e avisos.
/// Dados falsos para as telas Áudio, Diagnóstico e Saúde do SSD (sem nada pessoal).
fn configurar_demo_novas_telas(app: &AppState) {
    let eq: [f32; 10] = [3.0, 2.0, 1.0, 0.0, -0.5, 0.0, 0.5, 1.0, 2.0, 2.5];
    app.set_audio(AudioVm {
        output_enabled: true,
        preset: AudioPresetVm::Dynamic,
        eq_gains: ModelRc::new(VecModel::from(eq.to_vec())),
        noise_suppression: false,
        conference: ConferenceVm::Normal,
        pipewire_running: true,
        engine_running: true,
        output_running: true,
        input_running: false,
        output_target: texto("Alto-falantes internos (demonstração)"),
        input_target: SharedString::default(),
        error: SharedString::default(),
        applying: false,
    });

    let detalhe = |rotulo: &str, valor: &str, status: DiagStatusVm| DiagDetailVm {
        label: texto(rotulo),
        value: texto(valor),
        status,
    };
    let cartao = |kind: &str,
                  status: DiagStatusVm,
                  resumo: &str,
                  ultima: &str,
                  detalhes: Vec<DiagDetailVm>| DiagCardVm {
        kind: texto(kind),
        status,
        summary: texto(resumo),
        last_run: texto(ultima),
        details: ModelRc::new(VecModel::from(detalhes)),
        running: false,
        percent: 0,
        progress: SharedString::default(),
    };
    let data = "18/12/2026 22:10";
    app.set_diag(ModelRc::new(VecModel::from(vec![
        cartao(
            "memory",
            DiagStatusVm::Pass,
            "Nenhum erro na memória testada.",
            data,
            vec![detalhe("Memória testada", "512 MB", DiagStatusVm::Pass)],
        ),
        cartao(
            "disk",
            DiagStatusVm::Warning,
            "Disco com um aviso: reserva abaixo do ideal.",
            data,
            vec![
                detalhe("Autoteste curto", "Concluído", DiagStatusVm::Pass),
                detalhe("Reserva disponível", "88 %", DiagStatusVm::Warning),
                detalhe("Erros de mídia", "0", DiagStatusVm::Pass),
            ],
        ),
        cartao(
            "battery",
            DiagStatusVm::Pass,
            "Bateria saudável (97 %).",
            data,
            vec![detalhe("Saúde", "97 %", DiagStatusVm::Pass)],
        ),
        cartao(
            "cpu",
            DiagStatusVm::Pass,
            "Estresse de 45 s sem erros. Pico de 82 °C.",
            data,
            vec![detalhe("Pico", "82 °C", DiagStatusVm::Pass)],
        ),
        cartao(
            "thermal",
            DiagStatusVm::Warning,
            "Um sensor passou de 85 °C em algum momento.",
            data,
            vec![detalhe(
                "Sensor mais quente",
                "86 °C",
                DiagStatusVm::Warning,
            )],
        ),
        cartao(
            "wireless",
            DiagStatusVm::Pass,
            "Rede sem fio conectada.",
            data,
            Vec::new(),
        ),
        cartao(
            "firmware",
            DiagStatusVm::Skipped,
            "Não foi possível consultar o fwupd.",
            "",
            Vec::new(),
        ),
        cartao("full", DiagStatusVm::None, "", "", Vec::new()),
    ])));

    let pontos_desgaste: Vec<f32> = (0..12).map(|i| 2.0 + i as f32 * 0.17).collect();
    let pontos_gravado: Vec<f32> = (0..12).map(|i| 6.0 + ((i * 7) % 9) as f32).collect();
    app.set_ssd_wear_series(serie(&pontos_desgaste, 0.0, 10.0, " %", "01/12", "18/12"));
    app.set_ssd_written_series(serie(&pontos_gravado, 0.0, 20.0, " GB", "01/12", "18/12"));
    app.set_ssd_devices(ModelRc::new(VecModel::from(vec![SsdDeviceVm {
        device: texto("/dev/nvme0"),
        model: texto("SSD NVMe de demonstração"),
        protocol: texto("nvme"),
        capacity: texto("512 GB"),
        wear_percent: 4,
        spare_percent: 100,
        spare_threshold: 10,
        written: texto("11,8 TB"),
        read: texto("19,2 TB"),
        power_on_hours: 1260,
        power_cycles: 214,
        unsafe_shutdowns: 9,
        media_errors: 0,
        temperature: 41.0,
        smart: SsdSmartVm::Ok,
        error: SharedString::default(),
    }])));
    app.set_ssd_notice(SharedString::default());
}

fn aplicar_estado_degradado(ui: &AppWindow) {
    let app = ui.global::<AppState>();
    let mut caps = app.get_caps();
    caps.fn_lock = false;
    caps.kbd_backlight = false;
    caps.camera = false;
    caps.brightness = false;
    caps.charge_type_selector = false;
    caps.wifi = false;
    app.set_caps(caps);
    app.set_helper(HelperVm {
        version: SharedString::default(),
        state: HelperState::Missing,
        message: texto("O helper privilegiado não respondeu. Alterações estão desabilitadas."),
    });
    app.set_rules(ModelRc::new(VecModel::<RuleVm>::default()));
    let mut carregador = app.get_charger();
    carregador.mode = ChargerMode::Usb15a;
    carregador.level = ChargerLevel::Weak;
    app.set_charger(carregador);
    let mut b = app.get_battery();
    b.percent = 38;
    b.state = ChargeState::Discharging;
    b.minutes_remaining = 192;
    b.power_w = 14.2;
    b.travel = TravelVm {
        active: true,
        until_full: false,
        minutes_left: 125,
    };
    app.set_battery(b);
    let mut d = app.get_devices();
    d.fn_lock = false;
    app.set_devices(d);
    mostrar(
        ui,
        "Helper não respondeu. Usando dados de demonstração.",
        ToastKind::Warning,
    );
}

// Mostra uma mensagem no toast.
fn mostrar(ui: &AppWindow, mensagem: &str, tipo: ToastKind) {
    let app = ui.global::<AppState>();
    app.set_toast_message(texto(mensagem));
    app.set_toast_kind(tipo);
    app.set_toast_serial(app.get_toast_serial() + 1);
}

/// Roda a demo na thread principal (sem runtime nem D-Bus).
pub fn executar(captura: Option<PathBuf>) -> anyhow::Result<()> {
    shot::iniciar();
    let sob = shot::sobreposicoes();
    let lang = sob.idioma.clone().unwrap_or_else(|| "pt-BR".to_string());

    let ui = AppWindow::new()?;
    // A seleção precisa do contexto Slint, então vem depois de criar a janela.
    selecionar_idioma(&lang);
    configurar_demo(&ui, &lang);
    let estado = std::env::var("RV_DEMO_STATE").unwrap_or_default();
    aplicar_estado_carregador(&ui, &estado);
    if estado == "degraded" {
        aplicar_estado_degradado(&ui);
    }

    let tema = sob.tema.clone().unwrap_or_else(|| "light".to_string());
    ui.global::<Theme>().set_mode(match tema.as_str() {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => ThemeMode::System,
    });

    let pagina = sob.pagina.clone().unwrap_or_else(|| "home".to_string());
    ui.global::<AppState>().set_current_page(pagina_de(&pagina));

    if let Some(caminho) = captura {
        // Captura só a janela (não a tela inteira) e encerra.
        let fraca = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(1500), move || {
            if let Some(Err(e)) = fraca.upgrade().map(|ui| shot::capturar(&ui, &caminho)) {
                eprintln!("{e}");
            }
            let _ = slint::quit_event_loop();
        });
        ui.show()?;
        slint::run_event_loop()?;
        return Ok(());
    }

    ui.run()?;
    Ok(())
}

pub fn pagina_de(nome: &str) -> Page {
    match nome {
        "battery" => Page::Battery,
        "power" => Page::Power,
        "devices" => Page::Devices,
        "audio" => Page::Audio,
        "diagnostics" => Page::Diagnostics,
        "ssd" => Page::Ssd,
        "history" => Page::History,
        "rules" => Page::Rules,
        "system" => Page::System,
        "settings" => Page::Settings,
        _ => Page::Home,
    }
}
