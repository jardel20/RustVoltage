//! Testes puros do módulo de áudio: presets, pré-amplificação e geração dos arquivos do PipeWire.

use rv_core::audio::conf::{render_input_conf, render_output_conf};
use rv_core::audio::model::{BAND_FREQS_HZ, GAIN_MAX_DB, GAIN_MIN_DB};
use rv_core::audio::{AudioConfig, ConferenceMode, EqGraph, InputConfig, OutputPreset};

const ALVO: &str = "alsa_output.exemplo.HiFi__Speaker__sink";
const MIC: &str = "alsa_input.exemplo.HiFi__Mic1__source";

#[test]
fn presets_tem_bandas_dentro_do_intervalo() {
    let custom = [GAIN_MAX_DB; 10];
    for preset in OutputPreset::ALL {
        let Some(grafo) = EqGraph::for_preset(preset, &custom) else {
            assert_eq!(preset, OutputPreset::Off, "só Off não gera grafo");
            continue;
        };
        for (i, g) in grafo.gains_db.iter().enumerate() {
            assert!(
                (GAIN_MIN_DB..=GAIN_MAX_DB).contains(g),
                "preset {preset:?}, banda {} Hz, ganho {g} fora de [{GAIN_MIN_DB}, {GAIN_MAX_DB}]",
                BAND_FREQS_HZ[i]
            );
        }
        if let Some(hp) = grafo.highpass_hz {
            assert!(
                (20.0..=250.0).contains(&hp),
                "preset {preset:?}: passa-altas {hp} Hz fora do esperado"
            );
        }
    }
}

#[test]
fn preset_desligado_nao_gera_grafo() {
    assert!(EqGraph::for_preset(OutputPreset::Off, &[0.0; 10]).is_none());
}

#[test]
fn grafo_plano_nao_precisa_de_preamp() {
    let plano = EqGraph {
        highpass_hz: None,
        gains_db: [0.0; 10],
    };
    assert!(
        plano.preamp_db().abs() < 0.01,
        "preamp = {}",
        plano.preamp_db()
    );
}

#[test]
fn preamp_de_uma_banda_de_mais_12_db_e_menos_12() {
    let mut ganhos = [0.0; 10];
    ganhos[5] = 12.0; // 1 kHz
    let grafo = EqGraph {
        highpass_hz: None,
        gains_db: ganhos,
    };
    let preamp = grafo.preamp_db();
    assert!((preamp + 12.0).abs() < 0.2, "preamp = {preamp}");
}

#[test]
fn preamp_considera_a_soma_de_bandas_vizinhas() {
    // Três bandas de +12 dB em oitavas seguidas: a soma no meio passa de 12 dB.
    let mut ganhos = [0.0; 10];
    ganhos[5] = 12.0;
    ganhos[6] = 12.0;
    ganhos[7] = 12.0;
    let grafo = EqGraph {
        highpass_hz: None,
        gains_db: ganhos,
    };
    assert!(grafo.preamp_db() < -12.0, "preamp = {}", grafo.preamp_db());
    assert!(grafo.preamp_db() > -36.0);
}

#[test]
fn preamp_nunca_e_positiva() {
    let custom = [-12.0, 3.0, 6.0, -1.0, 0.0, 2.0, 12.0, -6.0, 1.0, 0.5];
    for preset in OutputPreset::ALL {
        if let Some(g) = EqGraph::for_preset(preset, &custom) {
            assert!(
                g.preamp_db() <= 0.0,
                "preset {preset:?}: preamp {}",
                g.preamp_db()
            );
        }
    }
}

#[test]
fn saida_gerada_tem_alvo_explicito_e_sem_protocolo_nativo() {
    let grafo = EqGraph::for_preset(OutputPreset::Voice, &[0.0; 10]).unwrap();
    let texto = render_output_conf(&grafo, ALVO);
    assert!(texto.contains(&format!("target.object = \"{ALVO}\"")));
    assert!(texto.contains("effect_input.rustvoltage"));
    assert!(texto.contains("node.passive  = true"));
    assert!(
        texto.contains("libpipewire-module-protocol-native"),
        "o filho precisa do protocolo para conectar-se"
    );
    assert!(
        !texto.contains("/home/"),
        "caminhos pessoais não podem entrar no arquivo"
    );
}

#[test]
fn snapshot_do_grafo_de_saida_pequeno() {
    // Snapshot do formato: passa-altas em 90 Hz, uma banda de +3 dB em 2 kHz.
    let mut ganhos = [0.0; 10];
    ganhos[6] = 3.0;
    let grafo = EqGraph {
        highpass_hz: Some(90.0),
        gains_db: ganhos,
    };
    let texto = render_output_conf(&grafo, ALVO);
    let esperado_trecho = concat!(
        "            filter.graph = {\n",
        "                nodes = [\n",
        "                    { type = builtin name = rv_preamp label = linear control = { \"Mult\" = 0.7080 } }\n",
        "                    { type = builtin name = rv_hp label = bq_highpass control = { \"Freq\" = 90.0 \"Q\" = 0.707 \"Gain\" = 0.0 } }\n",
    );
    assert!(texto.contains(esperado_trecho), "trecho ausente:\n{texto}");
    assert!(texto.contains(
        "{ type = builtin name = rv_band_7 label = bq_peaking control = { \"Freq\" = 2000.0 \"Q\" = 1.41 \"Gain\" = 3.00 } }"
    ));
    // Pré-amplificação de -3 dB (pico de +3 dB), ou seja, Mult = 10^(-3/20).
    assert!(texto.contains("\"Mult\" = 0.7080"));
    assert!(texto.contains("{ output = \"rv_hp:Out\" input = \"rv_band_1:In\" }"));
}

#[test]
fn saida_gerada_e_estavel_entre_chamadas() {
    let grafo = EqGraph::for_preset(OutputPreset::Music, &[0.0; 10]).unwrap();
    assert_eq!(
        render_output_conf(&grafo, ALVO),
        render_output_conf(&grafo, ALVO)
    );
}

#[test]
fn microfone_so_passa_altas_usa_aec_null_quando_tudo_desligado() {
    let cfg = InputConfig {
        high_pass: true,
        ..Default::default()
    };
    let texto = render_input_conf(&cfg, MIC);
    assert!(
        texto.contains("aec/libspa-aec-null"),
        "sem AEC nenhum, deve usar o null:\n{texto}"
    );
    assert!(texto.contains("rustvoltage_mic_aec"));
    assert!(texto.contains(&format!("target.object = \"{MIC}\"")));
}

#[test]
fn microfone_com_supressao_usa_webrtc() {
    let mut cfg = InputConfig::default();
    cfg.set_mode(ConferenceMode::OnlyMyVoice);
    let texto = render_input_conf(&cfg, MIC);
    assert!(texto.contains("aec/libspa-aec-webrtc"));
    assert!(texto.contains("webrtc.noise_suppression=true"));
    assert!(texto.contains("webrtc.gain_control=false"));
    assert!(texto.contains("monitor.mode = true"));
    assert!(
        texto.contains("\"Freq\" = 150.0"),
        "passa-altas do modo voz"
    );
    assert!(texto.contains("\"Gain\" = 3.0"), "presença do modo voz");
    assert!(texto.contains("node.name        = \"rustvoltage_mic\""));
}

#[test]
fn modos_de_conferencia_definem_as_opcoes() {
    let mut cfg = InputConfig::default();
    cfg.set_mode(ConferenceMode::Normal);
    assert!(!cfg.ativo());

    cfg.set_mode(ConferenceMode::OnlyMyVoice);
    assert!(cfg.noise_suppression && cfg.echo_cancel && cfg.high_pass && !cfg.auto_gain);

    cfg.set_mode(ConferenceMode::RoomManyVoices);
    assert!(!cfg.noise_suppression && cfg.echo_cancel && cfg.auto_gain && cfg.high_pass);
    assert!(cfg.presenca_db() == 0.0);
}

#[test]
fn eco_efetivo_reflete_a_limitacao_do_webrtc() {
    let com_supressao = InputConfig {
        noise_suppression: true,
        echo_cancel: false,
        ..Default::default()
    };
    assert!(
        com_supressao.eco_efetivo(),
        "com supressão ligada, o webrtc mantém o cancelamento"
    );
    let sem_nada = InputConfig {
        noise_suppression: false,
        echo_cancel: false,
        ..Default::default()
    };
    assert!(!sem_nada.eco_efetivo());
}

#[test]
fn validacao_rejeita_ganho_fora_do_intervalo_e_nome_inseguro() {
    let mut cfg = AudioConfig::default();
    cfg.output.custom_gains_db[3] = 13.0;
    assert!(cfg.validate().is_err());

    let mut cfg = AudioConfig::default();
    cfg.output.custom_gains_db[3] = f32::NAN;
    assert!(cfg.validate().is_err());

    let mut cfg = AudioConfig::default();
    cfg.output.target = Some("x\"; drop = 1".into());
    assert!(
        cfg.validate().is_err(),
        "nome com aspas quebraria o arquivo gerado"
    );

    let mut cfg = AudioConfig::default();
    cfg.input.target = Some(MIC.into());
    assert!(cfg.validate().is_ok());
}

#[test]
fn configuracao_padrao_nao_altera_nada() {
    let cfg = AudioConfig::default();
    assert_eq!(cfg.output.preset, OutputPreset::Off);
    assert!(!cfg.input.ativo());
    assert!(cfg.validate().is_ok());
}

#[test]
fn configuracao_faz_ida_e_volta_em_toml() {
    let mut cfg = AudioConfig::default();
    cfg.output.preset = OutputPreset::Movie;
    cfg.input.set_mode(ConferenceMode::RoomManyVoices);
    cfg.output.custom_gains_db[0] = -4.5;
    let texto = toml::to_string(&cfg).expect("serializa");
    let volta: AudioConfig = toml::from_str(&texto).expect("desserializa");
    assert_eq!(volta, cfg);
    // Campos ausentes voltam ao padrão.
    let vazio: AudioConfig = toml::from_str("").expect("TOML vazio");
    assert_eq!(vazio, AudioConfig::default());
}
