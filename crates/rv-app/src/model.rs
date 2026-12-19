//! Tipos trocados entre o controlador (runtime tokio) e a UI (thread do Slint).
//! Tudo aqui é `Send`: nada de `SharedString` nem `ModelRc`. A conversão para os
//! structs da UI acontece na thread principal (ver `vm.rs`).
use std::collections::BTreeMap;

use rv_core::audio::{AudioConfig, AudioStatus};
use rv_core::caps::Capabilities;
use rv_core::config::Config;
use rv_core::history::SsdPoint;
use rv_core::power::PowerProfile;
use rv_core::profiles::UserProfile;
use rv_core::rules::Rule;
use rv_core::snapshot::Snapshot;
use rv_core::system_info::SystemInfo;
use rv_dbus::{DiagnosticResult, SsdHealth};

use crate::convert::{Idioma, SerieTexto};

/// Ações que a UI acompanha (ocupado e erro). A ordem é a de `ACOES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Acao {
    ChargeMode,
    Conservation,
    Travel,
    PowerProfile,
    Epp,
    Turbo,
    PerfCap,
    FnLock,
    Camera,
    UsbCharging,
    KbdBacklight,
    Brightness,
    RuleSave,
    ProfileSave,
    Settings,
    FanMode,
    FanClean,
    ChargeLimit,
    FlipToBoot,
    Audio,
}

pub const ACOES: [Acao; 20] = [
    Acao::ChargeMode,
    Acao::Conservation,
    Acao::Travel,
    Acao::PowerProfile,
    Acao::Epp,
    Acao::Turbo,
    Acao::PerfCap,
    Acao::FnLock,
    Acao::Camera,
    Acao::UsbCharging,
    Acao::KbdBacklight,
    Acao::Brightness,
    Acao::RuleSave,
    Acao::ProfileSave,
    Acao::Settings,
    Acao::FanMode,
    Acao::FanClean,
    Acao::ChargeLimit,
    Acao::FlipToBoot,
    Acao::Audio,
];

impl Acao {
    pub fn indice(self) -> usize {
        ACOES.iter().position(|a| *a == self).unwrap_or(0)
    }

    /// Nome legível, usado nos toasts de sucesso e erro.
    pub fn nome(self, idioma: Idioma) -> &'static str {
        match self {
            Acao::ChargeMode => idioma.t("Modo de carga", "Charge mode"),
            Acao::Conservation => idioma.t("Conservação da bateria", "Battery conservation"),
            Acao::Travel => idioma.t("Modo viagem", "Travel mode"),
            Acao::PowerProfile => idioma.t("Perfil de energia", "Power profile"),
            Acao::Epp => idioma.t("Preferência de energia da CPU", "CPU energy preference"),
            Acao::Turbo => idioma.t("Turbo da CPU", "CPU turbo"),
            Acao::PerfCap => idioma.t("Teto de desempenho", "Performance cap"),
            Acao::FnLock => idioma.t("Fn Lock", "Fn Lock"),
            Acao::Camera => idioma.t("Câmera", "Camera"),
            Acao::UsbCharging => idioma.t("Carregamento USB", "USB charging"),
            Acao::KbdBacklight => idioma.t("Luz do teclado", "Keyboard backlight"),
            Acao::Brightness => idioma.t("Brilho da tela", "Screen brightness"),
            Acao::RuleSave => idioma.t("Regra", "Rule"),
            Acao::ProfileSave => idioma.t("Perfil", "Profile"),
            Acao::Settings => idioma.t("Configurações", "Settings"),
            Acao::FanMode => idioma.t("Modo do ventilador", "Fan mode"),
            Acao::FanClean => idioma.t("Limpeza de poeira", "Dust cleaning"),
            Acao::ChargeLimit => idioma.t("Limite de carga", "Charge limit"),
            Acao::FlipToBoot => idioma.t("Flip to Boot", "Flip to Boot"),
            Acao::Audio => idioma.t("Áudio", "Audio"),
        }
    }
}

/// Ocupado e erro de uma ação.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EstadoAcao {
    pub busy: bool,
    pub erro: String,
}

/// Estado do helper privilegiado, como a UI mostra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstadoHelper {
    Ok,
    Ausente,
    Desatualizado,
    Erro,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HelperVivo {
    pub estado: EstadoHelper,
    /// Versão do helper, vazia quando indisponível.
    pub versao: String,
    /// Texto do banner, já no idioma escolhido.
    pub mensagem: String,
    /// Timestamp UNIX do fim do modo viagem; 0 = inativo; `u64::MAX` = até encher.
    pub viagem_ate: u64,
}

/// Leituras de dispositivos que não passam pelo `Snapshot`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DispositivosVivo {
    pub fn_lock: Option<bool>,
    pub camera: Option<bool>,
    pub usb_charging: Option<bool>,
    pub fan_mode: Option<u8>,
    pub mic_mute_led: Option<bool>,
}

/// Foto completa, atualizada a cada ciclo de coleta.
#[derive(Debug, Clone)]
pub struct Vivo {
    pub caps: Capabilities,
    pub snapshot: Snapshot,
    pub perfil: Option<PowerProfile>,
    pub perfil_ppd: bool,
    pub helper: HelperVivo,
    pub dispositivos: DispositivosVivo,
    pub sistema: SystemInfo,
    pub acoes: Vec<EstadoAcao>,
    /// Idioma da interface, para formatar números (vírgula em pt-BR).
    pub idioma: crate::convert::Idioma,
    /// NetworkManager respondeu (Wi-Fi disponível para regras).
    pub wifi: bool,
    /// Limite de carga ativo (80..=99); `Some(0)` ou `None` = sem limite ou indisponível.
    pub limite_carga: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tipo {
    Sucesso,
    Erro,
}

/// Séries do histórico já prontas (texto), por intervalo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistoricoVivo {
    pub faixa: String,
    pub bateria: SerieTexto,
    pub potencia: SerieTexto,
    pub temperatura: SerieTexto,
    pub saude: SerieTexto,
    pub amostras: i32,
}

/// Janela principal: mostrar, ocultar, alternar ou encerrar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Janela {
    Mostrar,
    Alternar,
    Sair,
}

/// Estado do Hardware Scan: último resultado de cada tipo e o que está rodando.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiagVivo {
    /// Chave do tipo (`memory`, `battery`, ...) para o último resultado.
    pub resultados: BTreeMap<String, DiagnosticResult>,
    /// Tipos em execução: percentual e mensagem de progresso.
    pub rodando: BTreeMap<String, (u8, String)>,
}

/// Saúde dos SSDs e a tendência gravada no histórico.
#[derive(Debug, Clone, Default)]
pub struct SsdVivo {
    pub saude: Option<SsdHealth>,
    /// Motivo quando não foi possível ler (helper ausente, erro do smartctl).
    pub aviso: String,
    /// Pontos do dispositivo principal, dos últimos 90 dias.
    pub tendencia: Vec<SsdPoint>,
    /// Idioma para formatar tamanhos (vírgula em pt-BR).
    pub idioma: crate::convert::Idioma,
}

/// Equalizador e microfone, com o último estado do motor.
#[derive(Debug, Clone, Default)]
pub struct AudioVivo {
    pub config: AudioConfig,
    pub status: Option<AudioStatus>,
    pub erro: String,
    pub aplicando: bool,
}

/// Mensagem para a thread da UI.
#[derive(Debug, Clone)]
pub enum MsgUi {
    Vivo(Box<Vivo>),
    Regras(Vec<Rule>),
    Perfis {
        perfis: Vec<UserProfile>,
        ativo: Option<String>,
    },
    Config(Box<Config>, Idioma),
    Historico(Box<HistoricoVivo>),
    Toast(Tipo, String),
    Janela(Janela),
    Diag(Box<DiagVivo>),
    Ssd(Box<SsdVivo>),
    Audio(Box<AudioVivo>),
}

/// Monta a mensagem de um texto que o usuário vê (pt-BR ou inglês).
pub fn t(idioma: Idioma, pt: &str, en: &str) -> String {
    idioma.t(pt, en).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todas_as_acoes_tem_indice_unico() {
        for (i, a) in ACOES.iter().enumerate() {
            assert_eq!(a.indice(), i);
        }
    }
}
