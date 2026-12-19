//! Ligação com o helper privilegiado (`org.rustvoltage.Helper`).
//!
//! A conexão é DEDICADA, com `method_timeout` de 120 s: as escritas podem esperar a senha
//! do polkit. As leituras de PPD, logind e NetworkManager usam outra conexão (padrão), para
//! que uma espera de senha não trave o ciclo de coleta.
//!
//! Criar o proxy não prova que o helper existe: a presença é confirmada por `version()`.
//! Quando o nome muda de dono (`NameOwnerChanged`), a ligação é refeita logo.
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rv_core::helper::{BUS_NAME, HelperProxy, friendly_error};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

use crate::convert::Idioma;
use crate::model::EstadoHelper;

/// Eventos vindos do barramento do helper, entregues ao controlador.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvHelper {
    /// `SettingChanged`: algum ajuste mudou no helper.
    Ajuste,
    /// Mudança de `TravelModeUntil` (timestamp; 0 = inativo; u64::MAX = até encher).
    Viagem(u64),
    /// O nome do helper ganhou ou perdeu dono.
    Dono(bool),
}

/// Barramento usado pelo helper: sistema (padrão) ou sessão (`RV_HELPER_BUS=session`, testes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Barramento {
    Sistema,
    Sessao,
}

impl Barramento {
    pub fn do_ambiente() -> Self {
        match std::env::var("RV_HELPER_BUS").as_deref() {
            Ok("session") => Barramento::Sessao,
            _ => Barramento::Sistema,
        }
    }
}

/// Tempo máximo de uma chamada de escrita (inclui a espera pela senha do polkit).
pub const TIMEOUT_ESCRITA: Duration = Duration::from_secs(120);

const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

pub struct Enlace {
    conexao: Option<zbus::Connection>,
    proxy: Option<HelperProxy<'static>>,
    /// Assinaturas de sinais do proxy atual (trocadas a cada ligação).
    assinaturas: Vec<JoinHandle<()>>,
    /// Observação do dono do nome (vive enquanto o app roda).
    dono: Option<JoinHandle<()>>,
    tx: UnboundedSender<EvHelper>,
    pub estado: EstadoHelper,
    pub versao: String,
    pub viagem_ate: u64,
    proximo: Instant,
    atraso: Duration,
    /// Último erro de conexão, para o banner (sem repetir a cada ciclo).
    erro: String,
}

impl Enlace {
    /// Cria a conexão dedicada e observa o dono do nome. Não bloqueia no helper.
    pub async fn novo(tx: UnboundedSender<EvHelper>) -> Self {
        let barramento = Barramento::do_ambiente();
        let mut enlace = Enlace {
            conexao: None,
            proxy: None,
            assinaturas: Vec::new(),
            dono: None,
            tx,
            estado: EstadoHelper::Ausente,
            versao: String::new(),
            viagem_ate: 0,
            proximo: Instant::now(),
            atraso: BACKOFF_MIN,
            erro: String::new(),
        };
        enlace.conexao = match abrir_conexao(barramento).await {
            Ok(c) => {
                enlace.observar_dono(&c).await;
                Some(c)
            }
            Err(e) => {
                enlace.estado = EstadoHelper::Erro;
                enlace.erro = format!("barramento indisponível: {e}");
                None
            }
        };
        enlace
    }

    async fn observar_dono(&mut self, conexao: &zbus::Connection) {
        let Ok(dbus) = zbus::fdo::DBusProxy::new(conexao).await else {
            return;
        };
        let Ok(mut fluxo) = dbus.receive_name_owner_changed().await else {
            return;
        };
        let tx = self.tx.clone();
        self.dono = Some(tokio::spawn(async move {
            while let Some(sinal) = fluxo.next().await {
                let Ok(args) = sinal.args() else { continue };
                if args.name().as_str() != BUS_NAME {
                    continue;
                }
                let presente = args.new_owner().is_some();
                if tx.send(EvHelper::Dono(presente)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Proxy para as chamadas de escrita (clone barato), se o helper estiver ligado.
    pub fn proxy(&self) -> Option<HelperProxy<'static>> {
        self.proxy.clone()
    }

    pub fn conectado(&self) -> bool {
        self.proxy.is_some()
    }

    /// Tenta ligar ao helper, respeitando o intervalo de reconexão.
    pub async fn tentar(&mut self, forcar: bool) {
        if self.proxy.is_some() || (!forcar && Instant::now() < self.proximo) {
            return;
        }
        let Some(conexao) = self.conexao.clone() else {
            self.adiar();
            return;
        };
        let proxy = match HelperProxy::new(&conexao).await {
            Ok(p) => p,
            Err(e) => {
                self.registrar_falha(&e);
                return;
            }
        };
        match proxy.version().await {
            Ok(versao) => {
                self.versao = versao;
                self.estado = if self.versao == env!("CARGO_PKG_VERSION") {
                    EstadoHelper::Ok
                } else {
                    EstadoHelper::Desatualizado
                };
                self.viagem_ate = proxy.travel_mode_until().await.unwrap_or(0);
                self.atraso = BACKOFF_MIN;
                self.erro.clear();
                self.assinar(&proxy).await;
                self.proxy = Some(proxy);
            }
            Err(e) => self.registrar_falha(&e),
        }
    }

    fn registrar_falha(&mut self, e: &zbus::Error) {
        self.estado = if e_ausente(e) {
            EstadoHelper::Ausente
        } else {
            EstadoHelper::Erro
        };
        self.erro = friendly_error(e);
        self.versao.clear();
        self.adiar();
    }

    fn adiar(&mut self) {
        self.proximo = Instant::now() + self.atraso;
        self.atraso = (self.atraso * 2).min(BACKOFF_MAX);
    }

    /// Assina `SettingChanged` e `TravelModeUntil` do proxy atual (substitui as assinaturas
    /// anteriores). A observação de `NameOwnerChanged` tem tarefa própria e não é tocada.
    async fn assinar(&mut self, proxy: &HelperProxy<'static>) {
        for tarefa in self.assinaturas.drain(..) {
            tarefa.abort();
        }
        if let Ok(mut fluxo) = proxy.receive_setting_changed().await {
            let tx = self.tx.clone();
            self.assinaturas.push(tokio::spawn(async move {
                while fluxo.next().await.is_some() {
                    if tx.send(EvHelper::Ajuste).is_err() {
                        break;
                    }
                }
            }));
        }
        let mut fluxo_viagem = proxy.receive_travel_mode_until_changed().await;
        let tx = self.tx.clone();
        self.assinaturas.push(tokio::spawn(async move {
            while let Some(mudanca) = fluxo_viagem.next().await {
                let Ok(valor) = mudanca.get().await else {
                    continue;
                };
                if tx.send(EvHelper::Viagem(valor)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Rebaixa para "ausente" (o dono do nome saiu) e agenda nova tentativa imediata.
    pub fn desconectar(&mut self) {
        self.proxy = None;
        self.estado = EstadoHelper::Ausente;
        self.versao.clear();
        self.viagem_ate = 0;
        for tarefa in self.assinaturas.drain(..) {
            tarefa.abort();
        }
        self.atraso = BACKOFF_MIN;
        self.proximo = Instant::now();
    }

    /// Lê `TravelModeUntil` direto (o sinal pode atrasar). Desliga a ligação se o nome sumiu.
    pub async fn atualizar_viagem(&mut self) {
        let Some(proxy) = self.proxy.clone() else {
            return;
        };
        match proxy.travel_mode_until().await {
            Ok(v) => self.viagem_ate = v,
            Err(e) if e_ausente(&e) => self.desconectar(),
            Err(_) => {}
        }
    }

    /// Mensagem do banner no idioma pedido (vazia quando o helper está ok).
    pub fn mensagem(&self, idioma: Idioma) -> String {
        match self.estado {
            EstadoHelper::Ok => String::new(),
            EstadoHelper::Ausente => idioma
                .t(
                    "O helper privilegiado não está ativo. Ative services.rustvoltage.enable no NixOS e reconstrua o sistema. Os controles de escrita ficam desabilitados.",
                    "The privileged helper is not running. Enable services.rustvoltage.enable in NixOS and rebuild. Write controls are disabled.",
                )
                .to_owned(),
            EstadoHelper::Desatualizado => idioma
                .t(
                    "A versão do helper ({}) difere do app. Reconstrua o sistema para atualizar.",
                    "The helper version ({}) differs from the app. Rebuild the system to update it.",
                )
                .replace("{}", &self.versao),
            EstadoHelper::Erro => idioma
                .t(
                    "Não foi possível falar com o helper: {}",
                    "Could not reach the helper: {}",
                )
                .replace("{}", &self.erro),
        }
    }
}

/// `true` quando o erro significa "o helper não está no barramento".
fn e_ausente(e: &zbus::Error) -> bool {
    match e {
        zbus::Error::FDO(f) => matches!(
            f.as_ref(),
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_)
        ),
        zbus::Error::MethodError(nome, _, _) => matches!(
            nome.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
        ),
        _ => false,
    }
}

async fn abrir_conexao(barramento: Barramento) -> zbus::Result<zbus::Connection> {
    let builder = match barramento {
        Barramento::Sistema => zbus::connection::Builder::system(),
        Barramento::Sessao => zbus::connection::Builder::session(),
    };
    builder.method_timeout(TIMEOUT_ESCRITA).build().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_cresce_e_satura() {
        let mut atraso = BACKOFF_MIN;
        for _ in 0..10 {
            atraso = (atraso * 2).min(BACKOFF_MAX);
        }
        assert_eq!(atraso, BACKOFF_MAX);
    }
}
