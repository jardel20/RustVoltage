//! Parser de `pw-dump` com fixture fictícia (sem dados reais de máquina ou usuário).

use rv_core::audio::discovery::node_id_in;
use rv_core::audio::{DeviceKind, parse_pw_dump};

/// Dump mínimo e fictício: dois sinks físicos, uma fonte, um Bluetooth ausente, nós virtuais
/// do próprio app e um stream que não deve aparecer. Os padrões vêm do objeto `metadata`.
const DUMP: &str = r#"[
  { "id": 0, "type": "PipeWire:Interface:Core", "info": { "props": {} } },
  { "id": 31, "type": "PipeWire:Interface:Metadata",
    "props": { "metadata.name": "default" },
    "metadata": [
      { "subject": 0, "key": "default.configured.audio.sink", "type": "Spa:String:JSON", "value": { "name": "bluez_output.00_11_22_33_44_55.1" } },
      { "subject": 0, "key": "default.audio.sink", "type": "Spa:String:JSON", "value": { "name": "alsa_output.exemplo.HiFi__Speaker__sink" } },
      { "subject": 0, "key": "default.configured.audio.source", "type": "Spa:String:JSON", "value": { "name": "alsa_input.exemplo.HiFi__Mic1__source" } },
      { "subject": 0, "key": "default.audio.source", "type": "Spa:String:JSON", "value": { "name": "alsa_input.exemplo.HiFi__Mic1__source" } }
    ]
  },
  { "id": 40, "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Audio/Sink",
      "node.name": "alsa_output.exemplo.HiFi__Speaker__sink",
      "node.description": "Alto-falantes de exemplo",
      "device.form-factor": "internal" } } },
  { "id": 41, "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Audio/Sink",
      "node.name": "alsa_output.exemplo.HiFi__HDMI1__sink",
      "node.description": "Saída HDMI de exemplo" } } },
  { "id": 42, "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Audio/Source",
      "node.name": "alsa_input.exemplo.HiFi__Mic1__source",
      "node.description": "Microfone de exemplo" } } },
  { "id": 43, "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Audio/Source",
      "node.name": "alsa_output.exemplo.HiFi__Speaker__sink.monitor",
      "node.description": "Monitor de exemplo" } } },
  { "id": 50, "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Audio/Sink", "node.name": "effect_input.rustvoltage" } } },
  { "id": 51, "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Audio/Source", "node.name": "rustvoltage_mic" } } },
  { "id": 60, "type": "PipeWire:Interface:Node",
    "info": { "props": { "media.class": "Stream/Output/Audio", "node.name": "app-exemplo" } } }
]"#;

#[test]
fn separa_sinks_e_fontes_e_ignora_virtuais_e_monitores() {
    let d = parse_pw_dump(DUMP).expect("parse");
    let sinks: Vec<&str> = d.sinks.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        sinks,
        [
            "alsa_output.exemplo.HiFi__Speaker__sink",
            "alsa_output.exemplo.HiFi__HDMI1__sink"
        ]
    );
    let fontes: Vec<&str> = d.sources.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(fontes, ["alsa_input.exemplo.HiFi__Mic1__source"]);
}

#[test]
fn classifica_tipos_pela_heuristica() {
    let d = parse_pw_dump(DUMP).expect("parse");
    assert_eq!(d.sinks[0].kind, DeviceKind::Speakers);
    assert_eq!(d.sinks[1].kind, DeviceKind::Hdmi);
    assert_eq!(d.sources[0].kind, DeviceKind::Microphone);
}

#[test]
fn padrao_prefere_o_configurado_e_filtra_o_virtual() {
    let d = parse_pw_dump(DUMP).expect("parse");
    // O configurado aponta para um Bluetooth ausente. O padrão reportado é o configurado, mesmo
    // que a lista não o contenha: a UI decide o que fazer.
    assert_eq!(
        d.default_sink.as_deref(),
        Some("bluez_output.00_11_22_33_44_55.1")
    );
    assert_eq!(
        d.default_source.as_deref(),
        Some("alsa_input.exemplo.HiFi__Mic1__source")
    );
    assert_eq!(
        d.raw_default_sink.as_deref(),
        Some("bluez_output.00_11_22_33_44_55.1")
    );
}

#[test]
fn padrao_virtual_some_do_padrao_reportado() {
    let dump = DUMP.replace(
        "\"default.configured.audio.sink\", \"type\": \"Spa:String:JSON\", \"value\": { \"name\": \"bluez_output.00_11_22_33_44_55.1\" }",
        "\"default.configured.audio.sink\", \"type\": \"Spa:String:JSON\", \"value\": { \"name\": \"effect_input.rustvoltage\" }",
    );
    let d = parse_pw_dump(&dump).expect("parse");
    assert_eq!(
        d.default_sink, None,
        "o sink do próprio app nunca é o destino físico"
    );
    assert_eq!(
        d.raw_default_sink.as_deref(),
        Some("effect_input.rustvoltage")
    );
}

#[test]
fn encontra_id_de_no_pelo_nome() {
    assert_eq!(node_id_in(DUMP, "effect_input.rustvoltage"), Some(50));
    assert_eq!(node_id_in(DUMP, "rustvoltage_mic"), Some(51));
    assert_eq!(node_id_in(DUMP, "inexistente"), None);
}

#[test]
fn json_invalido_vira_erro_de_parse() {
    assert!(parse_pw_dump("não é json").is_err());
    assert!(
        parse_pw_dump("{}").is_err(),
        "pw-dump devolve sempre uma lista"
    );
}

#[test]
fn lista_vazia_nao_tem_dispositivos() {
    let d = parse_pw_dump("[]").expect("parse");
    assert!(d.sinks.is_empty() && d.sources.is_empty());
    assert_eq!(d.default_sink, None);
}
