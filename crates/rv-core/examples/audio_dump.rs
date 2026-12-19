//! Imprime dispositivos, situação e o arquivo gerado para um preset (somente leitura: não aplica
//! nada e não muda os padrões do sistema).
//!
//! Uso: `cargo run -p rv-core --example audio_dump -- [preset]`
//! Também imprime o arquivo do microfone no modo "Só a minha voz".
//! Presets: desligado, dinamico, filme, musica, voz, notebook, personalizado (padrão: voz).

use rv_core::audio::conf::{render_input_conf, render_output_conf};
use rv_core::audio::{
    AudioConfig, AudioEngine, ConferenceMode, EqGraph, OutputPreset, default_dir, discover,
};

fn preset_por_nome(nome: &str) -> OutputPreset {
    match nome {
        "desligado" => OutputPreset::Off,
        "dinamico" => OutputPreset::Dynamic,
        "filme" => OutputPreset::Movie,
        "musica" => OutputPreset::Music,
        "notebook" => OutputPreset::LaptopSpeakers,
        "personalizado" => OutputPreset::Custom,
        _ => OutputPreset::Voice,
    }
}

fn main() {
    let preset = preset_por_nome(&std::env::args().nth(1).unwrap_or_else(|| "voz".into()));

    println!("== Dispositivos ==");
    match discover() {
        Ok(d) => println!("{}", serde_json::to_string_pretty(&d).unwrap_or_default()),
        Err(e) => println!("indisponível: {e}"),
    }

    let dir = default_dir().unwrap_or_else(|| std::env::temp_dir().join("rustvoltage-audio-dump"));
    let mut motor = AudioEngine::new(dir);
    println!("\n== Situação ==");
    println!(
        "{}",
        serde_json::to_string_pretty(&motor.status()).unwrap_or_default()
    );

    let mut cfg = AudioConfig::default();
    cfg.output.preset = preset;
    println!("\n== Arquivo de saída gerado para {} ==", preset.nome());
    let alvo = discover()
        .ok()
        .and_then(|d| {
            d.default_sink
                .or_else(|| d.sinks.first().map(|s| s.name.clone()))
        })
        .unwrap_or_else(|| "alsa_output.exemplo".into());
    match EqGraph::for_preset(preset, &cfg.output.custom_gains_db) {
        Some(grafo) => print!("{}", render_output_conf(&grafo, &alvo)),
        None => println!("(preset Desligado: nenhum arquivo é gerado)"),
    }

    println!("\n== Arquivo de entrada (modo Só a minha voz) ==");
    let mut entrada = cfg.input.clone();
    entrada.set_mode(ConferenceMode::OnlyMyVoice);
    let mic = discover()
        .ok()
        .and_then(|d| {
            d.default_source
                .or_else(|| d.sources.first().map(|s| s.name.clone()))
        })
        .unwrap_or_else(|| "alsa_input.exemplo".into());
    print!("{}", render_input_conf(&entrada, &mic));
}
