//! Lógica do helper: aplica ajustes, persiste o estado desejado, controla o modo
//! viagem e emite sinais. Não conhece D-Bus de entrada; a camada `service` o chama.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rv_dbus::{HelperError, OBJECT_PATH, SettingKey, polkit};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use zbus::object_server::SignalEmitter;

use crate::authz::Authorizer;
use crate::service::HelperService;
use crate::state::{self, Persisted, Travel};
use crate::sysfs::Layout;
use crate::travel;

/// Opções de execução que não são o barramento.
#[derive(Debug, Clone)]
pub struct Config {
    /// Raiz do sysfs (`/` em produção).
    pub sysfs_root: PathBuf,
    /// Diretório do estado persistido (`$STATE_DIRECTORY`).
    pub state_dir: PathBuf,
}

/// Quem pediu a alteração. Usado só para autorização e para o log.
#[derive(Debug, Clone, Default)]
pub struct Caller {
    pub sender: Option<String>,
    pub uid: Option<u32>,
}

/// Resultado de um `set`: ou o valor foi escrito, ou foi guardado para o fim do modo viagem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Applied(String),
    Deferred,
}

#[derive(Default)]
struct Inner {
    persisted: Persisted,
    /// Tarefa que verifica o fim do modo viagem a cada 60 s.
    monitor: Option<JoinHandle<()>>,
}

/// Estado compartilhado do helper.
pub struct Engine {
    layout: Layout,
    state_dir: PathBuf,
    authz: Arc<dyn Authorizer>,
    /// Estado e tarefa de monitoramento. Nunca segurado durante a espera do polkit.
    inner: Mutex<Inner>,
    /// Espelho sem trava da propriedade `TravelModeUntil`.
    travel_until: AtomicU64,
    /// Conexão do barramento, para emitir sinais fora de um método D-Bus.
    conn: OnceLock<zbus::Connection>,
}

impl Engine {
    /// Descobre o sysfs e carrega o estado. Não toca nos arquivos ainda.
    pub fn new(cfg: &Config, authz: Arc<dyn Authorizer>) -> io::Result<Arc<Self>> {
        let layout = Layout::discover(&cfg.sysfs_root);
        let persisted = state::load(&cfg.state_dir)?;
        let until = persisted.travel.as_ref().map_or(0, |t| t.until);
        tracing::info!(
            raiz = %cfg.sysfs_root.display(),
            estado = %cfg.state_dir.display(),
            chaves = ?capabilities_of(&layout),
            "helper iniciado"
        );
        Ok(Arc::new(Self {
            layout,
            state_dir: cfg.state_dir.clone(),
            authz,
            inner: Mutex::new(Inner {
                persisted,
                monitor: None,
            }),
            travel_until: AtomicU64::new(until),
            conn: OnceLock::new(),
        }))
    }

    /// Registra a conexão usada para emitir sinais. Chamado uma vez por `serve`.
    pub fn attach(&self, conn: zbus::Connection) {
        let _ = self.conn.set(conn);
    }

    pub fn capabilities(&self) -> Vec<String> {
        capabilities_of(&self.layout)
    }

    pub fn travel_until(&self) -> u64 {
        self.travel_until.load(Ordering::SeqCst)
    }

    /// `Get`: lê o valor atual do sysfs.
    pub fn read(&self, key: SettingKey) -> Result<String, HelperError> {
        if !self.layout.supports(key) {
            return Err(unsupported(key));
        }
        self.layout.read(key).map_err(io_err)
    }

    /// `Set`: valida, pede autorização, grava (ou guarda, no modo viagem) e persiste.
    pub async fn set(
        &self,
        key: SettingKey,
        raw: &str,
        caller: &Caller,
    ) -> Result<Change, HelperError> {
        let value = key
            .validate(raw)
            .map_err(|e| HelperError::InvalidValue(e.to_string()))?;
        if !self.layout.supports(key) {
            return Err(unsupported(key));
        }
        self.authorize(caller, key.polkit_action()).await?;

        let mut inner = self.inner.lock().await;
        let deferred = matches!(&inner.persisted.travel, Some(t) if t.key == key.as_str());
        if deferred {
            // Durante o modo viagem o hardware continua em Standard. O valor escolhido
            // vira o modo a restaurar quando a viagem terminar.
            if let Some(t) = inner.persisted.travel.as_mut() {
                t.previous = value.clone();
            }
            state::save(&self.state_dir, &inner.persisted).map_err(io_err)?;
            tracing::info!(
                sender = ?caller.sender,
                uid = ?caller.uid,
                chave = key.as_str(),
                valor = %value,
                "modo viagem ativo: valor guardado para ser restaurado depois"
            );
            return Ok(Change::Deferred);
        }

        self.layout.write(key, &value).map_err(io_err)?;
        inner
            .persisted
            .settings
            .insert(key.as_str().to_owned(), value.clone());
        state::save(&self.state_dir, &inner.persisted).map_err(io_err)?;
        tracing::info!(
            sender = ?caller.sender,
            uid = ?caller.uid,
            chave = key.as_str(),
            valor = %value,
            "ajuste aplicado"
        );
        Ok(Change::Applied(value))
    }

    /// `StartTravelMode`: guarda o modo atual, força a carga completa e agenda a volta.
    /// Se o modo já estiver ativo, só troca o prazo e mantém o modo guardado.
    pub async fn start_travel(
        self: &Arc<Self>,
        hours: u32,
        caller: &Caller,
    ) -> Result<Option<(SettingKey, String)>, HelperError> {
        let key = self.layout.travel_key().ok_or_else(|| {
            HelperError::Unsupported(
                "modo viagem precisa de charge_types ou conservation_mode".into(),
            )
        })?;
        self.authorize(caller, polkit::BATTERY).await?;
        let until = deadline(hours);

        let mut inner = self.inner.lock().await;
        let applied = if let Some(t) = inner.persisted.travel.as_mut() {
            t.until = until;
            None
        } else {
            let previous = self.layout.read(key).map_err(io_err)?;
            let target = travel_target(key);
            self.layout.write(key, target).map_err(io_err)?;
            inner.persisted.travel = Some(Travel {
                key: key.as_str().to_owned(),
                previous,
                until,
            });
            Some((key, target.to_owned()))
        };
        state::save(&self.state_dir, &inner.persisted).map_err(io_err)?;
        self.travel_until.store(until, Ordering::SeqCst);
        self.ensure_monitor(&mut inner);
        tracing::info!(
            sender = ?caller.sender,
            uid = ?caller.uid,
            horas = hours,
            "modo viagem iniciado"
        );
        Ok(applied)
    }

    /// `StopTravelMode`: restaura o modo anterior agora. Sem efeito se não estiver ativo.
    pub async fn stop_travel(
        &self,
        caller: &Caller,
    ) -> Result<Option<(SettingKey, String)>, HelperError> {
        self.authorize(caller, polkit::BATTERY).await?;
        let mut inner = self.inner.lock().await;
        if inner.persisted.travel.is_none() {
            return Ok(None);
        }
        let restored = self.end_travel_locked(&mut inner)?;
        if let Some(handle) = inner.monitor.take() {
            handle.abort();
        }
        tracing::info!(sender = ?caller.sender, uid = ?caller.uid, "modo viagem encerrado pelo usuário");
        Ok(Some(restored))
    }

    /// Uma verificação da tarefa de monitoramento. Devolve `true` quando não há mais
    /// modo viagem e a tarefa pode parar.
    pub async fn travel_tick(self: &Arc<Self>, now: u64) -> bool {
        let mut inner = self.inner.lock().await;
        let Some(until) = inner.persisted.travel.as_ref().map(|t| t.until) else {
            return true;
        };
        if !travel::should_finish(self.layout.batteries_full(), now, until) {
            return false;
        }
        match self.end_travel_locked(&mut inner) {
            Ok(restored) => {
                tracing::info!("modo viagem encerrado (bateria cheia ou prazo vencido)");
                drop(inner);
                self.notify(Some(restored), true).await;
                true
            }
            Err(e) => {
                tracing::warn!(erro = %e, "não consegui restaurar o modo após a viagem; nova tentativa em 60 s");
                false
            }
        }
    }

    /// Reaplica o estado desejado. Usado no início e depois do resume.
    pub async fn reapply(&self) {
        let inner = self.inner.lock().await;
        self.apply_desired(&inner);
    }

    /// Inicialização: reaplica o estado e retoma o monitoramento se houver modo viagem.
    /// Chamar depois de `attach`.
    pub async fn startup(self: &Arc<Self>) {
        let mut inner = self.inner.lock().await;
        self.apply_desired(&inner);
        self.ensure_monitor(&mut inner);
    }

    /// Emite `SettingChanged` (se houver um valor aplicado) e/ou `TravelModeUntil` alterado.
    pub async fn notify(self: &Arc<Self>, applied: Option<(SettingKey, String)>, travel: bool) {
        let Some(conn) = self.conn.get() else {
            return;
        };
        let emitter = match SignalEmitter::new(conn, OBJECT_PATH) {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(erro = %e, "caminho do objeto inválido para sinal");
                return;
            }
        };
        if let Some((key, value)) = applied {
            let sent = HelperService::setting_changed(&emitter, key.as_str(), &value).await;
            if let Err(e) = sent {
                tracing::warn!(erro = %e, "falha ao emitir SettingChanged");
            }
        }
        if travel {
            let iface = HelperService::new(Arc::clone(self));
            if let Err(e) = iface.travel_mode_until_changed(&emitter).await {
                tracing::warn!(erro = %e, "falha ao emitir PropertiesChanged de TravelModeUntil");
            }
        }
    }

    /// Restaura o modo anterior e apaga o estado de viagem. Com o lock já tomado.
    /// Se a escrita falhar, o estado de viagem é mantido para nova tentativa.
    fn end_travel_locked(&self, inner: &mut Inner) -> Result<(SettingKey, String), HelperError> {
        let travel = inner
            .persisted
            .travel
            .clone()
            .ok_or_else(|| HelperError::Unsupported("modo viagem não está ativo".into()))?;
        let key: SettingKey = travel
            .key
            .parse()
            .map_err(|e: rv_dbus::UnknownKey| HelperError::Unsupported(e.to_string()))?;
        self.layout.write(key, &travel.previous).map_err(io_err)?;
        inner.persisted.travel = None;
        inner
            .persisted
            .settings
            .insert(key.as_str().to_owned(), travel.previous.clone());
        self.travel_until.store(0, Ordering::SeqCst);
        if let Err(e) = state::save(&self.state_dir, &inner.persisted) {
            tracing::error!(erro = %e, "modo restaurado, mas o estado não foi persistido");
        }
        Ok((key, travel.previous))
    }

    /// Escreve o estado desejado. No modo viagem, a chave de viagem vai para Standard.
    fn apply_desired(&self, inner: &Inner) {
        let travel_key = inner.persisted.travel.as_ref().map(|t| t.key.as_str());
        for (name, value) in &inner.persisted.settings {
            if Some(name.as_str()) == travel_key {
                continue;
            }
            let Ok(key) = name.parse::<SettingKey>() else {
                tracing::warn!(chave = %name, "chave desconhecida no estado; ignorada");
                continue;
            };
            if !self.layout.supports(key) {
                continue;
            }
            if let Err(e) = self.layout.write(key, value) {
                tracing::warn!(chave = %name, erro = %e, "não consegui reaplicar");
            } else {
                tracing::info!(chave = %name, valor = %value, "estado reaplicado");
            }
        }
        if let Some(travel) = &inner.persisted.travel {
            match travel.key.parse::<SettingKey>() {
                Ok(key) => {
                    if let Err(e) = self.layout.write(key, travel_target(key)) {
                        tracing::warn!(chave = %travel.key, erro = %e, "não consegui reaplicar o modo viagem");
                    }
                }
                Err(e) => tracing::warn!(erro = %e, "chave de viagem desconhecida"),
            }
        }
    }

    /// Garante que existe uma tarefa de monitoramento enquanto houver modo viagem.
    fn ensure_monitor(self: &Arc<Self>, inner: &mut Inner) {
        if inner.persisted.travel.is_none() {
            return;
        }
        if inner.monitor.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        inner.monitor = Some(tokio::spawn(travel::run(Arc::clone(self))));
    }

    async fn authorize(&self, caller: &Caller, action: &str) -> Result<(), HelperError> {
        match self.authz.authorize(caller.sender.as_deref(), action).await {
            Ok(true) => Ok(()),
            Ok(false) => {
                tracing::warn!(sender = ?caller.sender, uid = ?caller.uid, acao = action, "polkit negou a ação");
                Err(HelperError::NotAuthorized(format!(
                    "ação {action} não autorizada"
                )))
            }
            Err(e) => {
                tracing::error!(erro = %e, acao = action, "falha ao consultar o polkit");
                Err(HelperError::NotAuthorized(format!(
                    "polkit indisponível para {action}"
                )))
            }
        }
    }
}

/// Descobre o UID de quem enviou a mensagem, via `GetConnectionUnixUser`.
pub async fn uid_of(conn: &zbus::Connection, sender: &str) -> Option<u32> {
    let proxy = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let name = zbus::names::BusName::try_from(sender).ok()?;
    proxy.get_connection_unix_user(name).await.ok()
}

fn capabilities_of(layout: &Layout) -> Vec<String> {
    SettingKey::ALL
        .iter()
        .filter(|k| layout.supports(**k))
        .map(|k| k.as_str().to_owned())
        .collect()
}

/// Valor de "carga completa" para a chave do modo viagem.
fn travel_target(key: SettingKey) -> &'static str {
    match key {
        SettingKey::ChargeType => "Standard",
        _ => "0",
    }
}

/// Prazo UNIX em segundos. `hours == 0` significa "até a bateria encher".
fn deadline(hours: u32) -> u64 {
    if hours == 0 {
        u64::MAX
    } else {
        now_unix().saturating_add(u64::from(hours) * 3600)
    }
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unsupported(key: SettingKey) -> HelperError {
    HelperError::Unsupported(format!("{key} não existe nesta máquina"))
}

fn io_err(e: io::Error) -> HelperError {
    HelperError::Io(e.to_string())
}
