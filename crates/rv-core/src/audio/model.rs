//! Modelo de configuração de áudio: presets de saída, equalizador de 10 bandas,
//! modos de conferência do microfone e validação. Não toca no PipeWire.

use serde::{Deserialize, Serialize};

use super::AudioError;

/// Frequências centrais do equalizador gráfico de 10 bandas, em Hz.
pub const BAND_FREQS_HZ: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// Ganho mínimo e máximo permitidos em cada banda, em dB.
pub const GAIN_MIN_DB: f32 = -12.0;
pub const GAIN_MAX_DB: f32 = 12.0;

/// Q das bandas de largura de um oitavo (aproximadamente, Q = sqrt(2)).
pub const BAND_Q: f32 = 1.41;

/// Preset de saída (alto-falantes e fones).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputPreset {
    /// Sem processamento: o sink virtual não é criado e o padrão anterior é restaurado.
    #[default]
    Off,
    /// Realce leve de graves e agudos, mais claridade.
    Dynamic,
    /// Diálogo realçado e mais corpo nos graves.
    Movie,
    /// Curva em V suave.
    Music,
    /// Passa-altas e presença em 2 a 4 kHz, para voz e podcast.
    Voice,
    /// Compensação para alto-falantes pequenos de notebook.
    LaptopSpeakers,
    /// Equalizador gráfico definido pelo usuário (`custom_gains_db`).
    Custom,
}

impl OutputPreset {
    pub const ALL: [OutputPreset; 7] = [
        OutputPreset::Off,
        OutputPreset::Dynamic,
        OutputPreset::Movie,
        OutputPreset::Music,
        OutputPreset::Voice,
        OutputPreset::LaptopSpeakers,
        OutputPreset::Custom,
    ];

    /// Nome para exibição, em pt-BR.
    pub fn nome(self) -> &'static str {
        match self {
            OutputPreset::Off => "Desligado",
            OutputPreset::Dynamic => "Dinâmico",
            OutputPreset::Movie => "Filme",
            OutputPreset::Music => "Música",
            OutputPreset::Voice => "Voz/Podcast",
            OutputPreset::LaptopSpeakers => "Alto-falantes do notebook",
            OutputPreset::Custom => "Personalizado",
        }
    }
}

/// Grafo fixo de processamento de saída: passa-altas opcional, 10 bandas de pico e pré-amplificação
/// calculada. A topologia é sempre a mesma; só mudam os valores.
#[derive(Debug, Clone, PartialEq)]
pub struct EqGraph {
    /// Frequência do passa-altas, se o preset usar um.
    pub highpass_hz: Option<f32>,
    /// Ganho de cada uma das 10 bandas, em dB.
    pub gains_db: [f32; 10],
}

impl EqGraph {
    /// Grafo de um preset. `custom` é usado só por `OutputPreset::Custom`. `None` para `Off`.
    pub fn for_preset(preset: OutputPreset, custom: &[f32; 10]) -> Option<EqGraph> {
        let (highpass_hz, gains_db) = match preset {
            OutputPreset::Off => return None,
            OutputPreset::Dynamic => (None, [3.0, 2.0, 1.0, 0.0, -0.5, 0.0, 0.5, 1.0, 2.0, 2.5]),
            OutputPreset::Movie => (None, [3.0, 2.5, 1.5, 0.5, 0.0, 1.5, 2.5, 1.0, 0.0, -0.5]),
            OutputPreset::Music => (None, [3.0, 2.5, 1.0, -0.5, -1.5, -1.0, 0.5, 2.0, 3.0, 3.5]),
            OutputPreset::Voice => (
                Some(90.0),
                [-1.0, -0.5, 0.0, 0.5, 1.0, 2.0, 3.0, 3.0, 1.5, 0.0],
            ),
            OutputPreset::LaptopSpeakers => (
                Some(120.0),
                [0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 1.5, 1.5, 0.0, 0.0],
            ),
            OutputPreset::Custom => (None, *custom),
        };
        Some(EqGraph {
            highpass_hz,
            gains_db,
        })
    }

    /// Pré-amplificação (em dB, sempre <= 0) que evita clipping: o inverso do pico de ganho
    /// da cascata inteira, calculado em 48 kHz. Ver `super::conf::response_peak_db`.
    pub fn preamp_db(&self) -> f32 {
        -super::conf::response_peak_db(self).max(0.0)
    }
}

/// Modo de conferência do microfone. Cada modo define um conjunto de opções.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConferenceMode {
    /// Desligado: o microfone real é usado direto.
    #[default]
    Normal,
    /// Só a minha voz: supressão de ruído, passa-altas e presença em voz.
    OnlyMyVoice,
    /// Várias vozes na mesma sala: sem supressão de ruído, com AGC e passa-altas mais baixo.
    RoomManyVoices,
    /// Opções escolhidas à mão.
    Custom,
}

impl ConferenceMode {
    pub const ALL: [ConferenceMode; 4] = [
        ConferenceMode::Normal,
        ConferenceMode::OnlyMyVoice,
        ConferenceMode::RoomManyVoices,
        ConferenceMode::Custom,
    ];

    pub fn nome(self) -> &'static str {
        match self {
            ConferenceMode::Normal => "Normal",
            ConferenceMode::OnlyMyVoice => "Só a minha voz",
            ConferenceMode::RoomManyVoices => "Várias vozes/sala",
            ConferenceMode::Custom => "Personalizado",
        }
    }
}

/// Configuração de saída (alto-falantes/fones).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    pub preset: OutputPreset,
    /// Ganhos do equalizador personalizado, em dB, nas 10 bandas de `BAND_FREQS_HZ`.
    pub custom_gains_db: [f32; 10],
    /// `node.name` do sink físico de destino. `None` usa o padrão atual, antes da ativação.
    pub target: Option<String>,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            preset: OutputPreset::Off,
            custom_gains_db: [0.0; 10],
            target: None,
        }
    }
}

/// Configuração do microfone. As quatro opções booleanas são o que o módulo realmente aplica;
/// `mode` documenta de onde elas vieram (`set_mode` preenche as opções a partir do modo).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub mode: ConferenceMode,
    pub noise_suppression: bool,
    /// Cancelamento de eco. Veja a limitação em `InputConfig::eco_efetivo`.
    pub echo_cancel: bool,
    pub auto_gain: bool,
    /// Passa-altas de entrada (a frequência depende do modo).
    pub high_pass: bool,
    /// `node.name` do microfone físico de destino. `None` usa o padrão atual, antes da ativação.
    pub target: Option<String>,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            mode: ConferenceMode::Normal,
            noise_suppression: false,
            echo_cancel: false,
            auto_gain: false,
            high_pass: false,
            target: None,
        }
    }
}

impl InputConfig {
    /// Preenche as opções do modo. Para `Custom` mantém as opções atuais.
    pub fn set_mode(&mut self, mode: ConferenceMode) {
        self.mode = mode;
        match mode {
            ConferenceMode::Normal => {
                self.noise_suppression = false;
                self.echo_cancel = false;
                self.auto_gain = false;
                self.high_pass = false;
            }
            ConferenceMode::OnlyMyVoice => {
                self.noise_suppression = true;
                self.echo_cancel = true;
                self.auto_gain = false;
                self.high_pass = true;
            }
            ConferenceMode::RoomManyVoices => {
                self.noise_suppression = false;
                self.echo_cancel = true;
                self.auto_gain = true;
                self.high_pass = true;
            }
            ConferenceMode::Custom => {}
        }
    }

    /// Frequência de corte do passa-altas de entrada, em Hz. Sem passa-altas, 20 Hz (transparente).
    pub fn highpass_hz(&self) -> f32 {
        if !self.high_pass {
            return 20.0;
        }
        match self.mode {
            ConferenceMode::OnlyMyVoice => 150.0,
            _ => 80.0,
        }
    }

    /// Ganho (dB) de presença em torno de 3 kHz, usado só no modo "Só a minha voz".
    pub fn presenca_db(&self) -> f32 {
        if self.mode == ConferenceMode::OnlyMyVoice {
            3.0
        } else {
            0.0
        }
    }

    /// Verdadeiro se alguma opção pede o pipeline de microfone.
    pub fn ativo(&self) -> bool {
        self.noise_suppression || self.echo_cancel || self.auto_gain || self.high_pass
    }

    /// Cancelamento de eco que vai de fato para o PipeWire.
    ///
    /// Limitação: o plugin webrtc (`aec/libspa-aec-webrtc`) não expõe chave para desligar
    /// só o cancelamento de eco. Com supressão de ruído ou AGC ligados, o eco continua
    /// cancelado mesmo com `echo_cancel = false`. Só com as três opções desligadas o módulo
    /// usa `aec/libspa-aec-null`, que não cancela nada.
    pub fn eco_efetivo(&self) -> bool {
        self.echo_cancel || self.noise_suppression || self.auto_gain
    }
}

/// Configuração completa de áudio, persistida no config do app.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub output: OutputConfig,
    pub input: InputConfig,
}

impl AudioConfig {
    /// Valida ganhos e nomes de destino antes de gerar qualquer arquivo.
    pub fn validate(&self) -> Result<(), AudioError> {
        for (i, g) in self.output.custom_gains_db.iter().enumerate() {
            if !g.is_finite() || *g < GAIN_MIN_DB || *g > GAIN_MAX_DB {
                return Err(AudioError::InvalidConfig(format!(
                    "ganho da banda {} Hz fora do intervalo de {} a {} dB: {g}",
                    BAND_FREQS_HZ[i], GAIN_MIN_DB, GAIN_MAX_DB
                )));
            }
        }
        if let Some(t) = &self.output.target {
            check_node_name(t)?;
        }
        if let Some(t) = &self.input.target {
            check_node_name(t)?;
        }
        Ok(())
    }
}

/// Aceita só caracteres seguros para `node.name` dentro do arquivo gerado.
pub fn check_node_name(name: &str) -> Result<(), AudioError> {
    let ok = !name.is_empty()
        && name.len() <= 255
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(AudioError::InvalidConfig(format!(
            "nome de dispositivo inválido: {name:?}"
        )))
    }
}
