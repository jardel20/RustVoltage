//! Geração dos arquivos de configuração do PipeWire (`pipewire -c <arquivo>`) e cálculo da
//! resposta em frequência usada na pré-amplificação. Funções puras, sem I/O.
//!
//! Os arquivos seguem a sintaxe SPA-JSON do `libpipewire-module-filter-chain` e do
//! `libpipewire-module-echo-cancel` (PipeWire 1.6), com os plugins `builtin` `linear`,
//! `bq_highpass` e `bq_peaking`.

use std::fmt::Write;

use super::model::{BAND_FREQS_HZ, BAND_Q, EqGraph, InputConfig};

/// `node.name` do sink virtual de saída. Os apps e o padrão do sistema apontam para ele.
pub const OUTPUT_SINK_NAME: &str = "effect_input.rustvoltage";
/// `node.name` da fonte virtual do microfone.
pub const MIC_SOURCE_NAME: &str = "rustvoltage_mic";
/// Taxa usada no cálculo da resposta (o PipeWire roda em 48 kHz na máquina de referência).
pub const RATE_HZ: f64 = 48_000.0;

/// Cabeçalho comum. `protocol-native` é necessário para o filter-chain conectar-se como cliente
/// ao daemon já em execução (sem ele, `pw_context` falha com "PipeWire:Protocol:Native" não
/// suportado). Testado ao vivo: o filho não recriou `pipewire-0`, que segue sendo do daemon.
fn cabecalho(out: &mut String) {
    out.push_str("# Gerado pelo RustVoltage. Não edite: o arquivo é sobrescrito ao aplicar.\n");
    out.push_str("context.properties = {\n    log.level = 0\n}\n");
    out.push_str("context.spa-libs = {\n");
    out.push_str("    audio.convert.* = audioconvert/libspa-audioconvert\n");
    out.push_str("    support.*       = support/libspa-support\n");
    out.push_str("}\n");
    out.push_str("context.modules = [\n");
    out.push_str("    { name = libpipewire-module-rt\n        args = { }\n        flags = [ ifexists nofail ]\n    }\n");
    out.push_str("    { name = libpipewire-module-protocol-native }\n");
    out.push_str("    { name = libpipewire-module-client-node }\n");
    out.push_str("    { name = libpipewire-module-adapter }\n");
}

/// Resposta em magnitude (dB) de um biquad RBJ em `f` Hz, `Q` e ganho `db` (só para pico).
/// Retorna os coeficientes normalizados (b0, b1, b2, a1, a2), com a0 = 1.
fn coef_peaking(f0: f64, q: f64, db: f64) -> [f64; 5] {
    let a = 10f64.powf(db / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * f0 / RATE_HZ;
    let alpha = w0.sin() / (2.0 * q);
    let a0 = 1.0 + alpha / a;
    [
        (1.0 + alpha * a) / a0,
        (-2.0 * w0.cos()) / a0,
        (1.0 - alpha * a) / a0,
        (-2.0 * w0.cos()) / a0,
        (1.0 - alpha / a) / a0,
    ]
}

fn coef_highpass(f0: f64, q: f64) -> [f64; 5] {
    let w0 = 2.0 * std::f64::consts::PI * f0 / RATE_HZ;
    let alpha = w0.sin() / (2.0 * q);
    let a0 = 1.0 + alpha;
    [
        ((1.0 + w0.cos()) / 2.0) / a0,
        (-(1.0 + w0.cos())) / a0,
        ((1.0 + w0.cos()) / 2.0) / a0,
        (-2.0 * w0.cos()) / a0,
        (1.0 - alpha) / a0,
    ]
}

/// Magnitude em dB de um biquad com coeficientes `c` em `w` rad/amostra.
fn mag_db(c: [f64; 5], w: f64) -> f64 {
    let (b0, b1, b2, a1, a2) = (c[0], c[1], c[2], c[3], c[4]);
    // z^-1 = e^{-jw}
    let (cw, sw) = (w.cos(), w.sin());
    let (c2w, s2w) = ((2.0 * w).cos(), (2.0 * w).sin());
    let num_re = b0 + b1 * cw + b2 * c2w;
    let num_im = -(b1 * sw + b2 * s2w);
    let den_re = 1.0 + a1 * cw + a2 * c2w;
    let den_im = -(a1 * sw + a2 * s2w);
    let num = (num_re * num_re + num_im * num_im).sqrt();
    let den = (den_re * den_re + den_im * den_im).sqrt();
    20.0 * (num / den).max(1e-12).log10()
}

/// Maior ganho (dB) da cascata do grafo, amostrado em 20 Hz a 20 kHz em escala log.
/// Zero se o grafo não amplifica nada.
pub fn response_peak_db(graph: &EqGraph) -> f32 {
    let mut stages: Vec<[f64; 5]> = Vec::new();
    if let Some(hp) = graph.highpass_hz {
        stages.push(coef_highpass(
            f64::from(hp),
            std::f64::consts::FRAC_1_SQRT_2,
        ));
    }
    for (i, g) in graph.gains_db.iter().enumerate() {
        if *g != 0.0 {
            stages.push(coef_peaking(
                f64::from(BAND_FREQS_HZ[i]),
                f64::from(BAND_Q),
                f64::from(*g),
            ));
        }
    }
    let mut pico = 0.0f64;
    let passos = 512;
    for i in 0..=passos {
        let f = 20.0 * (1000.0f64).powf(f64::from(i) / f64::from(passos));
        let w = 2.0 * std::f64::consts::PI * f / RATE_HZ;
        let total: f64 = stages.iter().map(|c| mag_db(*c, w)).sum();
        pico = pico.max(total);
    }
    pico as f32
}

/// Escreve o trecho `filter.graph` do filter-chain, com preamp, passa-altas opcional e as 10 bandas.
fn grafo_saida(out: &mut String, graph: &EqGraph) {
    let preamp = 10f32.powf(graph.preamp_db() / 20.0);
    out.push_str("            filter.graph = {\n                nodes = [\n");
    let _ = writeln!(
        out,
        "                    {{ type = builtin name = rv_preamp label = linear control = {{ \"Mult\" = {preamp:.4} }} }}"
    );
    let mut nomes: Vec<String> = vec!["rv_preamp".into()];
    if let Some(hp) = graph.highpass_hz {
        let _ = writeln!(
            out,
            "                    {{ type = builtin name = rv_hp label = bq_highpass control = {{ \"Freq\" = {hp:.1} \"Q\" = 0.707 \"Gain\" = 0.0 }} }}"
        );
        nomes.push("rv_hp".into());
    }
    for (i, (f, g)) in BAND_FREQS_HZ.iter().zip(graph.gains_db.iter()).enumerate() {
        let nome = format!("rv_band_{}", i + 1);
        let _ = writeln!(
            out,
            "                    {{ type = builtin name = {nome} label = bq_peaking control = {{ \"Freq\" = {f:.1} \"Q\" = {BAND_Q:.2} \"Gain\" = {g:.2} }} }}"
        );
        nomes.push(nome);
    }
    out.push_str("                ]\n                links = [\n");
    for par in nomes.windows(2) {
        let _ = writeln!(
            out,
            "                    {{ output = \"{}:Out\" input = \"{}:In\" }}",
            par[0], par[1]
        );
    }
    out.push_str("                ]\n            }\n");
}

/// Arquivo de configuração do sink virtual de saída "RustVoltage".
///
/// `target` é o `node.name` do sink físico. O playback recebe `target.object` explícito, para
/// nunca seguir o padrão do sistema (que é o próprio sink virtual, o que faria um laço).
pub fn render_output_conf(graph: &EqGraph, target: &str) -> String {
    let mut out = String::new();
    cabecalho(&mut out);
    out.push_str("    { name = libpipewire-module-filter-chain\n        args = {\n");
    out.push_str("            node.description = \"RustVoltage\"\n");
    out.push_str("            media.name       = \"RustVoltage\"\n");
    grafo_saida(&mut out, graph);
    out.push_str("            audio.channels = 2\n            audio.position = [ FL FR ]\n");
    let _ = writeln!(
        out,
        "            capture.props = {{\n                node.name        = \"{OUTPUT_SINK_NAME}\"\n                node.description = \"RustVoltage\"\n                media.class      = Audio/Sink\n            }}"
    );
    let _ = writeln!(
        out,
        "            playback.props = {{\n                node.name     = \"effect_output.rustvoltage\"\n                node.passive  = true\n                target.object = \"{target}\"\n            }}"
    );
    out.push_str("        }\n    }\n]\n");
    out
}

/// Arquivo de configuração do microfone: echo-cancel (com supressão de ruído e AGC do webrtc)
/// seguido de um filter-chain com passa-altas e presença, expondo "RustVoltage Microfone".
///
/// `mic` é o `node.name` da fonte física. O echo-cancel usa `monitor.mode`: a referência do eco
/// é o monitor do padrão de saída (o sink virtual, quando ativo), não um sink que nenhum app
/// usa. Ver `InputConfig::eco_efetivo` sobre a limitação do webrtc.
pub fn render_input_conf(input: &InputConfig, mic: &str) -> String {
    let biblioteca = if input.eco_efetivo() {
        "aec/libspa-aec-webrtc"
    } else {
        "aec/libspa-aec-null"
    };
    let aec_args = format!(
        "webrtc.noise_suppression={} webrtc.gain_control={} webrtc.high_pass_filter=false",
        input.noise_suppression, input.auto_gain
    );
    let mut out = String::new();
    cabecalho(&mut out);
    out.push_str("    { name = libpipewire-module-echo-cancel\n        args = {\n");
    let _ = writeln!(out, "            library.name = \"{biblioteca}\"");
    out.push_str("            monitor.mode = true\n");
    let _ = writeln!(out, "            aec.args = \"{aec_args}\"");
    let _ = writeln!(
        out,
        "            capture.props = {{\n                node.name     = \"rustvoltage_mic_capture\"\n                target.object = \"{mic}\"\n            }}"
    );
    out.push_str(
        "            source.props = {\n                node.name        = \"rustvoltage_mic_aec\"\n                node.description = \"RustVoltage Microfone (cancelado)\"\n            }\n",
    );
    out.push_str("        }\n    }\n");
    out.push_str("    { name = libpipewire-module-filter-chain\n        args = {\n");
    out.push_str("            node.description = \"RustVoltage Microfone\"\n");
    out.push_str("            media.name       = \"RustVoltage Microfone\"\n");
    out.push_str("            filter.graph = {\n                nodes = [\n");
    let _ = writeln!(
        out,
        "                    {{ type = builtin name = rv_mic_hp label = bq_highpass control = {{ \"Freq\" = {:.1} \"Q\" = 0.707 \"Gain\" = 0.0 }} }}",
        input.highpass_hz()
    );
    let _ = writeln!(
        out,
        "                    {{ type = builtin name = rv_mic_presence label = bq_peaking control = {{ \"Freq\" = 3000.0 \"Q\" = 1.0 \"Gain\" = {:.1} }} }}",
        input.presenca_db()
    );
    out.push_str("                ]\n                links = [\n");
    out.push_str(
        "                    { output = \"rv_mic_hp:Out\" input = \"rv_mic_presence:In\" }\n",
    );
    out.push_str("                ]\n            }\n");
    out.push_str("            audio.channels = 2\n            audio.position = [ FL FR ]\n");
    out.push_str(
        "            capture.props = {\n                node.name     = \"rustvoltage_mic_in\"\n                node.passive  = true\n                target.object = \"rustvoltage_mic_aec\"\n            }\n",
    );
    let _ = writeln!(
        out,
        "            playback.props = {{\n                node.name        = \"{MIC_SOURCE_NAME}\"\n                node.description = \"RustVoltage Microfone\"\n                media.class      = Audio/Source\n            }}"
    );
    out.push_str("        }\n    }\n]\n");
    out
}
