//! Testes ao vivo, isolados: sobem um `pipewire -c` com o arquivo gerado, conferem os nós e
//! encerram pelo PID. Não chamam `wpctl set-default` nem mexem nos padrões.
//!
//! Só rodam com o PipeWire do usuário em execução:
//! `cargo test -p rv-core --test audio_live -- --ignored --nocapture`

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rv_core::audio::conf::{
    MIC_SOURCE_NAME, OUTPUT_SINK_NAME, render_input_conf, render_output_conf,
};
use rv_core::audio::discovery::{discover, node_id_in, pw_dump};
use rv_core::audio::{ConferenceMode, DeviceKind, EqGraph, InputConfig, OutputPreset};

/// Sobe `pipewire -c conf`, espera até 5 s pelo nó `nome` e encerra. Devolve (apareceu, log).
fn subir_e_verificar(conf: &std::path::Path, nome: &str) -> (bool, String) {
    let mut filho = Command::new("pipewire")
        .arg("-c")
        .arg(conf)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("pipewire -c");

    let limite = Instant::now() + Duration::from_secs(5);
    let mut achou = false;
    while Instant::now() < limite {
        if pw_dump()
            .ok()
            .and_then(|json| node_id_in(&json, nome))
            .is_some()
        {
            achou = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let morreu_cedo = filho.try_wait().expect("try_wait").is_some();
    let _ = filho.kill();
    let saida = filho.wait_with_output().expect("espera o filho");
    let log = String::from_utf8_lossy(&saida.stderr).into_owned();
    assert!(
        !morreu_cedo,
        "o processo caiu antes do fim do teste:\n{log}"
    );
    (achou, log)
}

#[test]
#[ignore = "exige PipeWire em execução; use --ignored"]
fn filter_chain_de_saida_sobe_cria_no_e_encerra_sem_mudar_padrao() {
    let antes = discover().expect("pw-dump precisa funcionar");
    let Some(alvo) = antes
        .sinks
        .iter()
        .find(|s| s.kind == DeviceKind::Speakers)
        .or(antes.sinks.first())
    else {
        eprintln!("nenhum sink físico; teste ignorado");
        return;
    };

    let dir = tempfile::tempdir().expect("diretório temporário");
    let conf = dir.path().join("teste-saida.conf");
    let grafo = EqGraph::for_preset(OutputPreset::Voice, &[0.0; 10]).unwrap();
    std::fs::write(&conf, render_output_conf(&grafo, &alvo.name)).expect("grava conf");

    let (achou, log) = subir_e_verificar(&conf, OUTPUT_SINK_NAME);
    let depois = discover().expect("pw-dump depois do teste");
    assert_eq!(
        antes.raw_default_sink, depois.raw_default_sink,
        "o padrão de saída não pode mudar"
    );
    assert_eq!(
        antes.raw_default_source, depois.raw_default_source,
        "o padrão de entrada não pode mudar"
    );
    assert!(achou, "o nó {OUTPUT_SINK_NAME} não apareceu; log:\n{log}");
}

#[test]
#[ignore = "exige PipeWire em execução; use --ignored"]
fn filter_chain_do_microfone_sobe_com_echo_cancel() {
    let antes = discover().expect("pw-dump precisa funcionar");
    let Some(mic) = antes
        .sources
        .iter()
        .find(|s| s.kind == DeviceKind::Microphone)
        .or(antes.sources.first())
    else {
        eprintln!("nenhuma fonte física; teste ignorado");
        return;
    };

    let mut entrada = InputConfig::default();
    entrada.set_mode(ConferenceMode::OnlyMyVoice);
    let dir = tempfile::tempdir().expect("diretório temporário");
    let conf = dir.path().join("teste-mic.conf");
    std::fs::write(&conf, render_input_conf(&entrada, &mic.name)).expect("grava conf");

    let (achou, log) = subir_e_verificar(&conf, MIC_SOURCE_NAME);
    let depois = discover().expect("pw-dump depois do teste");
    assert_eq!(
        antes.raw_default_source, depois.raw_default_source,
        "o padrão de entrada não pode mudar"
    );
    assert_eq!(
        antes.raw_default_sink, depois.raw_default_sink,
        "o padrão de saída não pode mudar"
    );
    assert!(achou, "o nó {MIC_SOURCE_NAME} não apareceu; log:\n{log}");
}

#[test]
#[ignore = "altera o padrão de saída por alguns segundos; rode só com --ignored, uma vez"]
fn motor_ativa_saida_e_restaura_o_padrao_original() {
    use rv_core::audio::{AudioConfig, AudioEngine};

    let antes = discover().expect("pw-dump precisa funcionar");
    let dir = tempfile::tempdir().expect("diretório temporário");
    let mut motor = AudioEngine::new(dir.path());

    let mut cfg = AudioConfig::default();
    cfg.output.preset = OutputPreset::Voice;
    let st = motor.apply(&cfg).expect("configuração válida");
    assert!(st.output_running, "saída não subiu: {st:?}");

    let durante = discover().expect("pw-dump com o motor ativo");
    assert_eq!(
        durante.raw_default_sink.as_deref(),
        Some(OUTPUT_SINK_NAME),
        "padrão deveria ser o sink virtual"
    );

    // Idempotente: aplicar de novo não muda o alvo nem reinicia.
    let st2 = motor.apply(&cfg).expect("segunda aplicação");
    assert_eq!(st.output_target, st2.output_target);

    motor.disable_all().expect("desativa");
    let depois = discover().expect("pw-dump depois de desativar");
    assert_eq!(
        antes.raw_default_sink, depois.raw_default_sink,
        "padrão de saída não foi restaurado"
    );
    assert!(
        !dir.path().join("output.conf").exists(),
        "disable_all remove o arquivo gerado"
    );
}
