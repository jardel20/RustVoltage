//! Lógica do helper: aplica ajustes, persiste o estado desejado, controla o modo
//! viagem, o limite de carga emulado, a limpeza de poeira do ventilador e os testes do
//! Hardware Scan. Não conhece D-Bus de entrada; a camada `service` o chama.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rv_dbus::diag::DiagnosticKind;
use rv_dbus::fan::{self, FAN_DUST_CLEANING, FAN_DUST_MAX_SECS, FAN_PERSISTENT_MODES};
use rv_dbus::limit::{self, CHARGE_LIMIT_OFF};
use rv_dbus::{DiagStatus, DiagnosticResult, HelperError, OBJECT_PATH, SettingKey, polkit};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use zbus::object_server::SignalEmitter;

use crate::authz::Authorizer;
use crate::service::HelperService;
use crate::state::{self, FanBoost, Persisted, Travel};
use crate::sysfs::{self, Layout};
use crate::{hwscan, smart, travel};

/// Ferramentas externas. Os caminhos vêm do build (`RV_SMARTCTL`, definido pelo Nix);
/// sem ele, o helper procura `smartctl` no PATH do próprio serviço.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    pub smartctl: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            smartctl: PathBuf::from(option_env!("RV_SMARTCTL").unwrap_or("smartctl")),
        }
    }
}

/// Opções de execução que não são o barramento.
#[derive(Debug, Clone)]
pub struct Config {
    /// Raiz do sysfs (`/` em produção).
    pub sysfs_root: PathBuf,
    /// Diretório do estado persistido (`$STATE_DIRECTORY`).
    pub state_dir: PathBuf,
    /// Programas externos (smartctl).
    pub tools: Tools,
    /// Teto da memória testada, em MiB (o teste usa no máximo metade da memória livre).
    pub memory_limit_mib: u64,
    /// Bytes lidos do disco no teste de leitura bruta, em MiB.
    pub disk_read_mib: u64,
    /// Liga a leitura bruta do disco (desligue em testes: o caminho não existe na árvore falsa).
    pub raw_read: bool,
    /// Tempo máximo esperando o autoteste curto, em segundos (0 = não roda o autoteste).
    pub self_test_max_secs: u64,
    /// Intervalo entre consultas ao autoteste, em milissegundos.
    pub self_test_poll_ms: u64,
}

impl Config {
    /// Configuração padrão: ferramentas do build e os tamanhos de uso real.
    pub fn new(sysfs_root: impl Into<PathBuf>, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            sysfs_root: sysfs_root.into(),
            state_dir: state_dir.into(),
            tools: Tools::default(),
            memory_limit_mib: 512,
            disk_read_mib: 1024,
            raw_read: true,
            self_test_max_secs: 240,
            self_test_poll_ms: 10_000,
        }
    }
}

/// Intervalo entre verificações do limite de carga.
pub const LIMIT_CHECK_EVERY: Duration = Duration::from_secs(60);
/// Intervalo entre verificações da limpeza de poeira.
const FAN_CHECK_EVERY: Duration = Duration::from_secs(5);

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
    /// Tarefa que encerra a limpeza de poeira no prazo.
    fan_monitor: Option<JoinHandle<()>>,
}

/// Diagnóstico em execução: id e sinal de cancelamento.
struct Ativo {
    id: String,
    cancelar: Arc<AtomicBool>,
}

/// Estado compartilhado do helper.
pub struct Engine {
    cfg: Config,
    layout: Layout,
    authz: Arc<dyn Authorizer>,
    /// Estado e tarefas de monitoramento. Nunca segurado durante a espera do polkit.
    inner: Mutex<Inner>,
    /// Espelho sem trava da propriedade `TravelModeUntil`.
    travel_until: AtomicU64,
    /// Espelho sem trava da propriedade `ChargeLimit` (0 = desativado).
    charge_limit: AtomicU8,
    /// Conexão do barramento, para emitir sinais fora de um método D-Bus.
    conn: OnceLock<zbus::Connection>,
    /// Único diagnóstico do helper em andamento, se houver.
    ativo: StdMutex<Option<Ativo>>,
    sequencia: AtomicU64,
}

impl Engine {
    /// Descobre o sysfs e carrega o estado. Não toca nos arquivos ainda.
    pub fn new(cfg: &Config, authz: Arc<dyn Authorizer>) -> io::Result<Arc<Self>> {
        let layout = Layout::discover(&cfg.sysfs_root);
        let persisted = state::load(&cfg.state_dir)?;
        let until = persisted.travel.as_ref().map_or(0, |t| t.until);
        let limite = persisted.charge_limit.unwrap_or(0);
        tracing::info!(
            raiz = %cfg.sysfs_root.display(),
            estado = %cfg.state_dir.display(),
            chaves = ?capabilities_of(&layout),
            "helper iniciado"
        );
        Ok(Arc::new(Self {
            cfg: cfg.clone(),
            layout,
            authz,
            inner: Mutex::new(Inner {
                persisted,
                monitor: None,
                fan_monitor: None,
            }),
            travel_until: AtomicU64::new(until),
            charge_limit: AtomicU8::new(limite),
            conn: OnceLock::new(),
            ativo: StdMutex::new(None),
            sequencia: AtomicU64::new(1),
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

    /// Limite de carga ativo (80..=99), ou 0 se desativado.
    pub fn charge_limit_value(&self) -> u8 {
        self.charge_limit.load(Ordering::SeqCst)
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
        // Escolher um modo de carga à mão desliga o limite emulado (escolha documentada:
        // o pedido mais recente do usuário vence). A limpeza só vale depois de gravar.
        let limpa_limite = key == SettingKey::ChargeType && inner.persisted.charge_limit.is_some();
        let deferred = matches!(&inner.persisted.travel, Some(t) if t.key == key.as_str());
        if deferred {
            // Durante o modo viagem o hardware continua em Standard. O valor escolhido
            // vira o modo a restaurar quando a viagem terminar.
            if let Some(t) = inner.persisted.travel.as_mut() {
                t.previous = value.clone();
            }
            if limpa_limite {
                inner.persisted.charge_limit = None;
                self.charge_limit.store(0, Ordering::SeqCst);
            }
            state::save(&self.cfg.state_dir, &inner.persisted).map_err(io_err)?;
            tracing::info!(
                sender = ?caller.sender,
                uid = ?caller.uid,
                chave = key.as_str(),
                valor = %value,
                "modo viagem ativo: valor guardado para ser restaurado depois"
            );
            return Ok(Change::Deferred);
        }
        if key == SettingKey::FanMode && inner.persisted.fan_boost.is_some() {
            // Durante a limpeza de poeira, a escolha vira o modo a restaurar depois.
            if let Some(b) = inner.persisted.fan_boost.as_mut() {
                b.previous = value.clone();
            }
            state::save(&self.cfg.state_dir, &inner.persisted).map_err(io_err)?;
            return Ok(Change::Deferred);
        }

        self.layout.write(key, &value).map_err(io_err)?;
        inner
            .persisted
            .settings
            .insert(key.as_str().to_owned(), value.clone());
        if limpa_limite {
            inner.persisted.charge_limit = None;
            self.charge_limit.store(0, Ordering::SeqCst);
            tracing::info!("limite de carga desligado pela escolha manual do modo de carga");
        }
        state::save(&self.cfg.state_dir, &inner.persisted).map_err(io_err)?;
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
        state::save(&self.cfg.state_dir, &inner.persisted).map_err(io_err)?;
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
        self.apply_limit_locked(&inner);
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
                self.apply_limit_locked(&inner);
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

    /// `SetChargeLimit`: limite entre 80 e 99 é emulado; 100 desliga a emulação.
    pub async fn set_charge_limit(
        self: &Arc<Self>,
        percent: u8,
        caller: &Caller,
    ) -> Result<(), HelperError> {
        let limite = limit::check(percent).map_err(HelperError::InvalidValue)?;
        if !self.layout.supports(SettingKey::ChargeType) {
            return Err(HelperError::Unsupported(
                "o limite de carga precisa de charge_types, que este notebook não expõe".into(),
            ));
        }
        self.authorize(caller, polkit::BATTERY).await?;
        let novo = (limite < CHARGE_LIMIT_OFF).then_some(limite);

        let mut inner = self.inner.lock().await;
        if novo.is_none() && inner.persisted.travel.is_none() {
            // Sem limite: volta ao modo que o usuário escolheu (ou Standard).
            let modo = inner
                .persisted
                .settings
                .get(SettingKey::ChargeType.as_str())
                .cloned()
                .unwrap_or_else(|| "Standard".to_owned());
            self.layout
                .write(SettingKey::ChargeType, &modo)
                .map_err(io_err)?;
        }
        inner.persisted.charge_limit = novo;
        state::save(&self.cfg.state_dir, &inner.persisted).map_err(io_err)?;
        self.charge_limit.store(novo.unwrap_or(0), Ordering::SeqCst);
        self.apply_limit_locked(&inner);
        drop(inner);
        tracing::info!(limite = limite, "limite de carga ajustado");
        self.emitir_limite().await;
        Ok(())
    }

    /// Verificação periódica do limite de carga (também chamada ao iniciar).
    pub async fn limit_tick(&self) {
        let inner = self.inner.lock().await;
        self.apply_limit_locked(&inner);
    }

    /// Decide e grava o modo de carga pelo limite emulado. Não faz nada sem limite ativo,
    /// durante o modo viagem ou sem carregador (na bateria não se troca o modo).
    fn apply_limit_locked(&self, inner: &Inner) {
        let Some(limite) = inner.persisted.charge_limit else {
            return;
        };
        if !limit::is_active(Some(limite)) || inner.persisted.travel.is_some() {
            return;
        }
        if !self.layout.ac_online() {
            return;
        }
        let Some(capacidade) = self.layout.capacity() else {
            return;
        };
        let atual = self.layout.read(SettingKey::ChargeType).ok();
        let alvo = limit::decide(limite, capacidade, atual.as_deref());
        if atual.as_deref() == Some(alvo) {
            return;
        }
        match self.layout.write(SettingKey::ChargeType, alvo) {
            Ok(()) => tracing::info!(
                limite = limite,
                capacidade = capacidade,
                modo = alvo,
                "limite de carga: modo ajustado"
            ),
            Err(e) => tracing::warn!(erro = %e, "limite de carga: não consegui gravar o modo"),
        }
    }

    /// `StartFanDustCleaning`: põe o ventilador em "limpeza de poeira" pelo prazo dado e
    /// depois restaura o modo anterior. Se já estiver em limpeza, só troca o prazo.
    pub async fn start_fan_dust_cleaning(
        self: &Arc<Self>,
        segundos: u32,
        caller: &Caller,
    ) -> Result<(), HelperError> {
        if segundos == 0 || segundos > FAN_DUST_MAX_SECS {
            return Err(HelperError::InvalidValue(format!(
                "duração de {segundos} s fora de 1 a {FAN_DUST_MAX_SECS} s"
            )));
        }
        if !self.layout.supports(SettingKey::FanMode) {
            return Err(unsupported(SettingKey::FanMode));
        }
        self.authorize(caller, polkit::DEVICES).await?;
        let ate = now_unix().saturating_add(u64::from(segundos));

        let mut inner = self.inner.lock().await;
        if let Some(b) = inner.persisted.fan_boost.as_mut() {
            b.until = ate;
        } else {
            let atual = self.layout.read(SettingKey::FanMode).map_err(io_err)?;
            let previous = fan::parse_mode(&atual)
                .filter(|m| FAN_PERSISTENT_MODES.contains(m))
                .map_or_else(|| "1".to_owned(), |m| m.to_string());
            self.layout
                .write(SettingKey::FanMode, &FAN_DUST_CLEANING.to_string())
                .map_err(io_err)?;
            inner.persisted.fan_boost = Some(FanBoost {
                previous,
                until: ate,
            });
        }
        state::save(&self.cfg.state_dir, &inner.persisted).map_err(io_err)?;
        self.ensure_fan_monitor(&mut inner);
        drop(inner);
        tracing::info!(
            segundos = segundos,
            "limpeza de poeira do ventilador iniciada"
        );
        self.notify(
            Some((SettingKey::FanMode, FAN_DUST_CLEANING.to_string())),
            false,
        )
        .await;
        Ok(())
    }

    /// Uma verificação da limpeza de poeira. Devolve `true` quando ela terminou (ou não
    /// existe mais) e a tarefa pode parar.
    pub async fn fan_tick(self: &Arc<Self>, now: u64) -> bool {
        let mut inner = self.inner.lock().await;
        let Some(boost) = inner.persisted.fan_boost.clone() else {
            return true;
        };
        if now < boost.until {
            return false;
        }
        if let Err(e) = self.layout.write(SettingKey::FanMode, &boost.previous) {
            tracing::warn!(erro = %e, "limpeza de poeira: não consegui restaurar o ventilador; nova tentativa em 5 s");
            return false;
        }
        inner.persisted.fan_boost = None;
        inner.persisted.settings.insert(
            SettingKey::FanMode.as_str().to_owned(),
            boost.previous.clone(),
        );
        if let Err(e) = state::save(&self.cfg.state_dir, &inner.persisted) {
            tracing::error!(erro = %e, "ventilador restaurado, mas o estado não foi persistido");
        }
        drop(inner);
        tracing::info!(modo = %boost.previous, "limpeza de poeira encerrada; ventilador restaurado");
        self.notify(Some((SettingKey::FanMode, boost.previous)), false)
            .await;
        true
    }

    /// `StartDiagnostic`: roda `memory` ou `disk` em segundo plano e devolve o id. O
    /// progresso e o fim chegam pelos sinais `DiagnosticProgress` e `DiagnosticFinished`.
    pub async fn start_diagnostic(
        self: &Arc<Self>,
        kind: &str,
        caller: &Caller,
    ) -> Result<String, HelperError> {
        let tipo: DiagnosticKind = kind
            .parse()
            .map_err(|e: String| HelperError::Unsupported(e))?;
        if !tipo.runs_in_helper() {
            return Err(HelperError::Unsupported(format!(
                "o teste {kind} roda no aplicativo; o helper executa memory e disk"
            )));
        }
        self.authorize(caller, polkit::DIAGNOSTICS).await?;

        let cancelar = Arc::new(AtomicBool::new(false));
        let id = format!("diag-{}", self.sequencia.fetch_add(1, Ordering::SeqCst));
        {
            let mut ativo = self.ativo.lock().unwrap_or_else(|e| e.into_inner());
            if ativo.is_some() {
                return Err(HelperError::Unsupported(
                    "já há um diagnóstico em andamento".into(),
                ));
            }
            *ativo = Some(Ativo {
                id: id.clone(),
                cancelar: Arc::clone(&cancelar),
            });
        }
        tracing::info!(teste = kind, id = %id, "diagnóstico iniciado");

        let me = Arc::clone(self);
        let id_task = id.clone();
        tokio::spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u8, String)>();
            let cfg = me.cfg.clone();
            let cancelar_teste = Arc::clone(&cancelar);
            let mut tarefa = tokio::task::spawn_blocking(move || {
                let mut progresso = |p: u8, m: &str| {
                    let _ = tx.send((p, m.to_owned()));
                };
                hwscan::run(tipo, &cfg, &cancelar_teste, &mut progresso)
            });
            let mut aberto = true;
            let resultado = loop {
                tokio::select! {
                    msg = rx.recv(), if aberto => match msg {
                        Some((p, m)) => me.emitir_progresso(&id_task, tipo, p, &m).await,
                        None => aberto = false,
                    },
                    res = &mut tarefa => break res,
                }
            };
            let agora = now_unix();
            let resultado = resultado.unwrap_or_else(|e| DiagnosticResult {
                kind: tipo,
                status: DiagStatus::Fail,
                started: agora,
                finished: agora,
                summary: format!("Falha interna no teste: {e}"),
                details: Vec::new(),
            });
            {
                let mut inner = me.inner.lock().await;
                inner
                    .persisted
                    .last_diagnostics
                    .insert(tipo.as_str().to_owned(), resultado.clone());
                if let Err(e) = state::save(&me.cfg.state_dir, &inner.persisted) {
                    tracing::warn!(erro = %e, "resultado do diagnóstico não foi persistido");
                }
            }
            {
                let mut ativo = me.ativo.lock().unwrap_or_else(|e| e.into_inner());
                if ativo.as_ref().is_some_and(|a| a.id == id_task) {
                    *ativo = None;
                }
            }
            let json = serde_json::to_string(&resultado).unwrap_or_else(|_| "{}".to_owned());
            tracing::info!(teste = tipo.as_str(), id = %id_task, "diagnóstico encerrado");
            me.emitir_fim(&id_task, tipo, &json).await;
        });
        Ok(id)
    }

    /// `CancelDiagnostic`: pede o cancelamento se `id` for o teste em andamento.
    pub fn cancel_diagnostic(&self, id: &str) {
        let ativo = self.ativo.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = ativo.as_ref().filter(|a| a.id == id) {
            a.cancelar.store(true, Ordering::SeqCst);
        }
    }

    /// `LastDiagnostics`: mapa JSON `{tipo: DiagnosticResult}` com os últimos resultados.
    pub async fn last_diagnostics_json(&self) -> String {
        let inner = self.inner.lock().await;
        serde_json::to_string(&inner.persisted.last_diagnostics).unwrap_or_else(|_| "{}".into())
    }

    /// `SsdHealth`: leitura SMART de todos os discos, em JSON. Bloqueante no smartctl,
    /// então roda fora do executor.
    pub async fn ssd_health_json(&self) -> String {
        let discos = sysfs::disks(&self.cfg.sysfs_root);
        let smartctl = self.cfg.tools.smartctl.clone();
        let agora = now_unix();
        let saude = tokio::task::spawn_blocking(move || smart::health(&smartctl, &discos, agora))
            .await
            .unwrap_or_default();
        serde_json::to_string(&saude).unwrap_or_else(|_| "{}".into())
    }

    /// Reaplica o estado desejado após o resume. O ventilador não entra aqui: o firmware
    /// pode ter trocado o `fan_mode` ao mudar o perfil, e reaplicar brigaria com ele.
    pub async fn reapply(&self) {
        let inner = self.inner.lock().await;
        self.apply_desired(&inner, false);
        self.apply_limit_locked(&inner);
    }

    /// Inicialização: reaplica o estado e retoma os monitoramentos (modo viagem, limpeza
    /// de poeira e limite de carga). Chamar depois de `attach`.
    pub async fn startup(self: &Arc<Self>) {
        let mut inner = self.inner.lock().await;
        self.apply_desired(&inner, true);
        self.ensure_monitor(&mut inner);
        if inner.persisted.fan_boost.is_some() {
            if let Err(e) = self
                .layout
                .write(SettingKey::FanMode, &FAN_DUST_CLEANING.to_string())
            {
                tracing::warn!(erro = %e, "limpeza de poeira interrompida pelo boot não pôde ser retomada");
            }
            self.ensure_fan_monitor(&mut inner);
        }
        self.charge_limit
            .store(inner.persisted.charge_limit.unwrap_or(0), Ordering::SeqCst);
        self.apply_limit_locked(&inner);
        drop(inner);
        let me = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(LIMIT_CHECK_EVERY).await;
                me.limit_tick().await;
            }
        });
    }

    /// Emite `SettingChanged` (se houver um valor aplicado) e as propriedades alteradas.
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
        let mexeu_no_limite = matches!(&applied, Some((SettingKey::ChargeType, _)));
        if let Some((key, value)) = applied {
            let sent = HelperService::setting_changed(&emitter, key.as_str(), &value).await;
            if let Err(e) = sent {
                tracing::warn!(erro = %e, "falha ao emitir SettingChanged");
            }
        }
        let iface = HelperService::new(Arc::clone(self));
        let emitido = if travel {
            iface.travel_mode_until_changed(&emitter).await
        } else {
            Ok(())
        };
        if let Err(e) = emitido {
            tracing::warn!(erro = %e, "falha ao emitir PropertiesChanged de TravelModeUntil");
        }
        if travel || mexeu_no_limite {
            self.emitir_limite().await;
        }
    }

    async fn emitir_limite(self: &Arc<Self>) {
        let Some(conn) = self.conn.get() else {
            return;
        };
        if let Ok(emitter) = SignalEmitter::new(conn, OBJECT_PATH) {
            let iface = HelperService::new(Arc::clone(self));
            if let Err(e) = iface.charge_limit_changed(&emitter).await {
                tracing::warn!(erro = %e, "falha ao emitir PropertiesChanged de ChargeLimit");
            }
        }
    }

    async fn emitir_progresso(&self, id: &str, kind: DiagnosticKind, percent: u8, msg: &str) {
        let Some(conn) = self.conn.get() else {
            return;
        };
        let Ok(emitter) = SignalEmitter::new(conn, OBJECT_PATH) else {
            return;
        };
        if let Err(e) =
            HelperService::diagnostic_progress(&emitter, id, kind.as_str(), percent, msg).await
        {
            tracing::warn!(erro = %e, "falha ao emitir DiagnosticProgress");
        }
    }

    async fn emitir_fim(&self, id: &str, kind: DiagnosticKind, json: &str) {
        let Some(conn) = self.conn.get() else {
            return;
        };
        let Ok(emitter) = SignalEmitter::new(conn, OBJECT_PATH) else {
            return;
        };
        if let Err(e) = HelperService::diagnostic_finished(&emitter, id, kind.as_str(), json).await
        {
            tracing::warn!(erro = %e, "falha ao emitir DiagnosticFinished");
        }
    }

    /// Encerra o modo viagem: restaura o modo anterior e apaga o estado de viagem. Com o
    /// lock já tomado. Se a escrita falhar, o estado de viagem é mantido para nova tentativa.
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
        if let Err(e) = state::save(&self.cfg.state_dir, &inner.persisted) {
            tracing::error!(erro = %e, "modo restaurado, mas o estado não foi persistido");
        }
        Ok((key, travel.previous))
    }

    /// Escreve o estado desejado. No modo viagem, a chave de viagem vai para Standard.
    /// Com limite de carga ativo, `charge_type` fica com o limite (que decide o modo).
    /// `boot = false` (resume) não reescreve `fan_mode`; ver [`Engine::reapply`].
    fn apply_desired(&self, inner: &Inner, boot: bool) {
        let travel_key = inner.persisted.travel.as_ref().map(|t| t.key.as_str());
        let limite_ativa = limit::is_active(inner.persisted.charge_limit);
        let limpando = inner.persisted.fan_boost.is_some();
        for (name, value) in &inner.persisted.settings {
            if Some(name.as_str()) == travel_key {
                continue;
            }
            if name == SettingKey::ChargeType.as_str() && limite_ativa {
                continue;
            }
            if name == SettingKey::FanMode.as_str() && (!boot || limpando) {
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

    /// Garante a tarefa que encerra a limpeza de poeira no prazo.
    fn ensure_fan_monitor(self: &Arc<Self>, inner: &mut Inner) {
        if inner.persisted.fan_boost.is_none() {
            return;
        }
        if inner.fan_monitor.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let me = Arc::clone(self);
        inner.fan_monitor = Some(tokio::spawn(async move {
            loop {
                if me.fan_tick(now_unix()).await {
                    break;
                }
                tokio::time::sleep(FAN_CHECK_EVERY).await;
            }
        }));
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
