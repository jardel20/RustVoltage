//! Descoberta de sinks e fontes físicas via `pw-dump` (JSON do PipeWire).
//!
//! O parser é uma função pura (`parse_pw_dump`), testada com fixtures fictícias. A chamada ao
//! binário fica em `pw_dump`, que trata a ausência do programa com uma mensagem amigável.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::AudioError;
use super::conf::{MIC_SOURCE_NAME, OUTPUT_SINK_NAME};

/// Tipo de dispositivo, deduzido do nome do nó e das propriedades (heurística).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// Alto-falantes internos do notebook.
    Speakers,
    /// Fones de ouvido ou headset com fio.
    Headphones,
    /// Saída HDMI ou DisplayPort (monitor ou TV).
    Hdmi,
    /// Dispositivo Bluetooth.
    Bluetooth,
    /// Microfone (interno, webcam ou headset).
    Microphone,
    /// Não reconhecido.
    Other,
}

impl DeviceKind {
    /// Nome para exibição, em pt-BR.
    pub fn nome(self) -> &'static str {
        match self {
            DeviceKind::Speakers => "Alto-falantes internos",
            DeviceKind::Headphones => "Fones de ouvido",
            DeviceKind::Hdmi => "HDMI/DisplayPort",
            DeviceKind::Bluetooth => "Bluetooth",
            DeviceKind::Microphone => "Microfone",
            DeviceKind::Other => "Outro dispositivo",
        }
    }
}

/// Um sink ou fonte físico.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevice {
    /// Id do nó na sessão atual. Muda a cada reinício: use `name` para persistir.
    pub id: u32,
    /// `node.name`, estável entre reinícios. É o valor de `OutputConfig::target` e `InputConfig::target`.
    pub name: String,
    /// `node.description`, para exibição.
    pub description: String,
    pub kind: DeviceKind,
}

/// Dispositivos encontrados e os padrões atuais.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevices {
    /// Sinks físicos (sem os virtuais do RustVoltage).
    pub sinks: Vec<AudioDevice>,
    /// Fontes físicas (sem monitores e sem os virtuais do RustVoltage).
    pub sources: Vec<AudioDevice>,
    /// Sink padrão, preferindo o configurado pelo usuário e caindo no efetivo.
    pub default_sink: Option<String>,
    /// Fonte padrão, com a mesma regra.
    pub default_source: Option<String>,
    /// Padrão de saída sem filtrar virtuais. Usado para saber se o padrão ainda é o sink do RustVoltage.
    #[serde(skip)]
    pub raw_default_sink: Option<String>,
    /// Padrão de entrada sem filtrar virtuais.
    #[serde(skip)]
    pub raw_default_source: Option<String>,
}

/// Executa `pw-dump` e devolve o JSON. Ausência do binário ou falha vira `AudioError`.
pub fn pw_dump() -> Result<String, AudioError> {
    let saida = std::process::Command::new("pw-dump")
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => AudioError::ToolMissing("pw-dump"),
            _ => AudioError::PipeWireUnavailable(e.to_string()),
        })?;
    if !saida.status.success() {
        return Err(AudioError::PipeWireUnavailable(
            String::from_utf8_lossy(&saida.stderr).trim().to_string(),
        ));
    }
    String::from_utf8(saida.stdout)
        .map_err(|_| AudioError::Parse("saída de pw-dump não é UTF-8".into()))
}

/// Descobre dispositivos no PipeWire em execução.
pub fn discover() -> Result<AudioDevices, AudioError> {
    parse_pw_dump(&pw_dump()?)
}

/// Interpreta o JSON de `pw-dump` (lista de objetos com `type` e `info`/`props`).
pub fn parse_pw_dump(json: &str) -> Result<AudioDevices, AudioError> {
    let raiz: Value = serde_json::from_str(json)
        .map_err(|e| AudioError::Parse(format!("JSON de pw-dump inválido: {e}")))?;
    let objetos = raiz
        .as_array()
        .ok_or_else(|| AudioError::Parse("pw-dump não devolveu uma lista".into()))?;

    let mut out = AudioDevices::default();
    let mut configurado_sink = None;
    let mut efetivo_sink = None;
    let mut configurado_source = None;
    let mut efetivo_source = None;

    for obj in objetos {
        let tipo = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if tipo == "PipeWire:Interface:Metadata" {
            let nome = obj
                .pointer("/props/metadata.name")
                .and_then(Value::as_str)
                .unwrap_or("");
            if nome == "default" {
                for m in obj
                    .get("metadata")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let chave = m.get("key").and_then(Value::as_str).unwrap_or("");
                    let nome_no = m
                        .pointer("/value/name")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    match chave {
                        "default.configured.audio.sink" => configurado_sink = nome_no,
                        "default.audio.sink" => efetivo_sink = nome_no,
                        "default.configured.audio.source" => configurado_source = nome_no,
                        "default.audio.source" => efetivo_source = nome_no,
                        _ => {}
                    }
                }
            }
            continue;
        }
        if tipo != "PipeWire:Interface:Node" {
            continue;
        }
        let props = match obj.pointer("/info/props") {
            Some(p) => p,
            None => continue,
        };
        let classe = props
            .get("media.class")
            .and_then(Value::as_str)
            .unwrap_or("");
        let lado_sink = match classe {
            "Audio/Sink" => true,
            "Audio/Source" => false,
            _ => continue,
        };
        let name = props
            .get("node.name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() || e_virtual(&name) {
            continue;
        }
        let id = obj.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;
        let description = props
            .get("node.description")
            .and_then(Value::as_str)
            .unwrap_or(&name)
            .to_string();
        let kind = classificar(&name, &description, props, lado_sink);
        let dispositivo = AudioDevice {
            id,
            name,
            description,
            kind,
        };
        if lado_sink {
            out.sinks.push(dispositivo);
        } else if !dispositivo.name.ends_with(".monitor") {
            out.sources.push(dispositivo);
        }
    }

    out.raw_default_sink = configurado_sink.or(efetivo_sink);
    out.raw_default_source = configurado_source.or(efetivo_source);
    out.default_sink = out.raw_default_sink.clone().filter(|n| !e_virtual(n));
    out.default_source = out.raw_default_source.clone().filter(|n| !e_virtual(n));
    Ok(out)
}

/// Id do nó com `node.name` igual a `name`, ou `None` se ele não existe no dump.
pub fn node_id_in(json: &str, name: &str) -> Option<u32> {
    let raiz: Value = serde_json::from_str(json).ok()?;
    raiz.as_array()?.iter().find_map(|obj| {
        if obj.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Node") {
            return None;
        }
        let ok = obj.pointer("/info/props/node.name").and_then(Value::as_str) == Some(name);
        if ok {
            obj.get("id").and_then(Value::as_u64).map(|i| i as u32)
        } else {
            None
        }
    })
}

/// Nós criados pelo próprio RustVoltage ou pelo filter-chain/echo-cancel não são destinos físicos.
pub fn e_virtual(name: &str) -> bool {
    name == OUTPUT_SINK_NAME
        || name == MIC_SOURCE_NAME
        || name.starts_with("effect_")
        || name.starts_with("rustvoltage_")
}

/// Heurística de tipo a partir de `node.name`, `node.description` e `device.form-factor`.
fn classificar(name: &str, descricao: &str, props: &Value, sink: bool) -> DeviceKind {
    let n = name.to_lowercase();
    let d = descricao.to_lowercase();
    let forma = props
        .get("device.form-factor")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if n.starts_with("bluez_") || n.contains("bluez") {
        return DeviceKind::Bluetooth;
    }
    if n.contains("hdmi") || n.contains("displayport") || d.contains("hdmi") {
        return DeviceKind::Hdmi;
    }
    if !sink {
        if forma.contains("microphone")
            || forma.contains("webcam")
            || n.contains("mic")
            || d.contains("microphone")
        {
            return DeviceKind::Microphone;
        }
        return DeviceKind::Other;
    }
    if forma.contains("headphone")
        || forma.contains("headset")
        || n.contains("headphone")
        || n.contains("headset")
    {
        return DeviceKind::Headphones;
    }
    if forma.contains("internal") || forma.contains("speaker") || n.contains("speaker") {
        return DeviceKind::Speakers;
    }
    DeviceKind::Other
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn e_virtual_reconhece_nos_do_proprio_app() {
        assert!(e_virtual(OUTPUT_SINK_NAME));
        assert!(e_virtual(MIC_SOURCE_NAME));
        assert!(e_virtual("effect_output.rustvoltage"));
        assert!(!e_virtual("alsa_output.exemplo"));
    }
}
