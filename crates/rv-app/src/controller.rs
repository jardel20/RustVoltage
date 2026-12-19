//! Controlador: o laço assíncrono do app (runtime tokio, thread de fundo).
//!
//! Recebe comandos da UI e da bandeja, faz a coleta periódica, grava o histórico, roda as
//! regras e os alertas, executa as ações (helper, PPD, logind) e empurra o estado para a
//! UI. A thread da UI nunca espera nada daqui: toda mensagem sai por `Saida`, que agenda a
//! atualização no laço de eventos do Slint.
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rv_core::battery::ChargeStatus;
use rv_core::caps::{self, Capabilities};
use rv_core::config::{self, Config, ThemeMode};
use rv_core::display::{self, Brightness};
use rv_core::helper::{MSG_HELPER_AUSENTE, friendly_error};
use rv_core::history::{self, History};
use rv_core::network;
use rv_core::notify_policy::{Alert, AlertTracker};
use rv_core::power::{self, PowerProfile, PowerProfiles};
use rv_core::profiles;
use rv_core::rules::{self, Action, RuleContext, RuleEngine};
use rv_core::snapshot::{self, Snapshot};
use rv_core::sysfs::SysfsRoot;
use rv_core::system_info::{self, SystemInfo};
use rv_core::thermal;
use rv_core::usbc;
use rv_dbus::SettingKey;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::convert::{
    self, Idioma, PerfilUi, RegraUi, idioma_efetivo, serie, temperaturas_sustentadas,
};
use crate::helper_link::{Enlace, EvHelper};
use crate::model::{
    ACOES, Acao, DispositivosVivo, EstadoAcao, HistoricoVivo, Janela, MsgUi, Tipo, Vivo, t,
};
use crate::shot::Sobreposicoes;
use crate::tray::Bandeja;

/// Função que entrega uma mensagem à thread da UI (agenda no laço do Slint).
pub type Saida = Arc<dyn Fn(MsgUi) + Send + Sync>;

/// Comandos vindos da UI e da bandeja.
#[derive(Debug)]
pub enum Cmd {
    PaginaSelecionada,
    Atualizar,
    HelperTentar,
    ModoCarga(String),
    Conservacao(bool),
    Viagem { ate_encher: bool, horas: i32 },
    CancelarViagem,
    PerfilEnergia(PowerProfile),
    Epp(String),
    Turbo(bool),
    TetoDesempenho(i32),
    FnLock(bool),
    Camera(bool),
    UsbCarregamento(bool),
    LuzTeclado(i32),
    Brilho(i32),
    Faixa(String),
    RegraSalvar(RegraUi),
    RegraExcluir(String),
    RegraHabilitar(String, bool),
    PerfilSalvar(PerfilUi),
    PerfilExcluir(String),
    PerfilAtivar(String),
    AjusteTexto(String, String),
    AjusteBool(String, bool),
    AjusteInt(String, i32),
    CopiarFicha,
    Janela(Janela),
}

/// Eventos internos (de tarefas em segundo plano).
#[derive(Debug)]
enum Interno {
    Ppd(PowerProfile),
    Concluida {
        acao: Acao,
        erro: Option<String>,
        sucesso: Option<String>,
    },
}

/// Visibilidade da janela, escrita pela thread da UI.
pub struct Visibilidade {
    pub visivel: std::sync::atomic::AtomicBool,
    pub acordar: Notify,
}

pub struct Controlador {
    saida: Saida,
    cmd_rx: UnboundedReceiver<Cmd>,
    interno_tx: UnboundedSender<Interno>,
    interno_rx: UnboundedReceiver<Interno>,
    helper_rx: UnboundedReceiver<EvHelper>,
    visibilidade: Arc<Visibilidade>,
    enlace: Enlace,
    sistema_bus: Option<zbus::Connection>,
    ppd: Option<PowerProfiles>,
    caps: Capabilities,
    raiz: SysfsRoot,
    sistema: SystemInfo,
    cfg: Config,
    sobre: Sobreposicoes,
    /// `History` tem conexão SQLite (não é `Sync`); o mutex deixa o controlador ser `Send`.
    historico: std::sync::Mutex<Option<History>>,
    motor: RuleEngine,
    alertas: AlertTracker,
    quente_desde: HashMap<String, Instant>,
    acoes: Vec<EstadoAcao>,
    ultimo: Option<Vivo>,
    perfil_ativo: Option<String>,
    faixa: String,
    ssid: Option<String>,
    /// Há NetworkManager respondendo (Wi-Fi disponível para regras).
    wifi: bool,
    ssid_lido: Option<Instant>,
    ultima_amostra: Option<Instant>,
    ultimo_dia_saude: Option<i64>,
    ultimo_historico_push: Option<Instant>,
    salvar_pendente: Option<Instant>,
    bandeja: Option<ksni::Handle<Bandeja>>,
    proximo: Instant,
}

const ATRASO_TEMPERATURA: Duration = Duration::from_secs(30);
const INTERVALO_SSID: Duration = Duration::from_secs(30);
const INTERVALO_HISTORICO_UI: Duration = Duration::from_secs(60);

impl Controlador {
    /// Prepara o controlador: conexões, capacidades, configuração e histórico.
    pub async fn criar(
        saida: Saida,
        cmd_rx: UnboundedReceiver<Cmd>,
        visibilidade: Arc<Visibilidade>,
        sobre: Sobreposicoes,
    ) -> Controlador {
        let (helper_tx, helper_rx) = tokio::sync::mpsc::unbounded_channel();
        let (interno_tx, interno_rx) = tokio::sync::mpsc::unbounded_channel();
        let enlace = Enlace::novo(helper_tx).await;

        let sistema_bus = match zbus::Connection::system().await {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(erro = %e, "barramento do sistema indisponível");
                None
            }
        };

        let raiz = SysfsRoot::new("/");
        let mut caps = caps::probe(&raiz);
        let mut ppd = None;
        let mut wifi = false;
        if let Some(bus) = &sistema_bus {
            if let Err(e) = caps::probe_dbus(&mut caps, bus).await {
                tracing::warn!(erro = %e, "não consegui verificar o power-profiles-daemon");
            }
            ppd = PowerProfiles::connect(bus).await.ok();
            caps.power_profiles_daemon = ppd.is_some();
            wifi = network::current_ssid(bus).await.is_ok();
        }
        let ssid = match &sistema_bus {
            Some(bus) if wifi => network::current_ssid(bus).await.ok().flatten(),
            _ => None,
        };

        // Primeira execução: sem arquivo de configuração, começa com os exemplos do core.
        let primeira_execucao = config::config_path().is_some_and(|p| !p.exists());
        let mut cfg = config::load();
        if primeira_execucao {
            cfg.rules = rules::default_rules();
            cfg.profiles = profiles::default_profiles();
            if let Err(e) = config::save(&cfg) {
                tracing::warn!(erro = %e, "não consegui gravar a configuração inicial");
            }
        }

        let historico = match History::open_default() {
            Ok(h) => {
                if let Err(e) = h.prune(cfg.history_retention_days) {
                    tracing::warn!(erro = %e, "falha ao limpar o histórico antigo");
                }
                Some(h)
            }
            Err(e) => {
                tracing::warn!(erro = %e, "histórico indisponível; a coleta segue sem gravar");
                None
            }
        };

        let sistema = system_info::read(&raiz);
        Controlador {
            saida,
            cmd_rx,
            interno_tx,
            interno_rx,
            helper_rx,
            visibilidade,
            enlace,
            sistema_bus,
            ppd,
            caps,
            raiz,
            sistema,
            motor: RuleEngine::new(cfg.rules.clone()),
            cfg,
            sobre,
            historico: std::sync::Mutex::new(historico),
            alertas: AlertTracker::new(),
            quente_desde: HashMap::new(),
            acoes: vec![EstadoAcao::default(); ACOES.len()],
            ultimo: None,
            perfil_ativo: None,
            faixa: "24h".into(),
            ssid,
            wifi,
            ssid_lido: Some(Instant::now()),
            ultima_amostra: None,
            ultimo_dia_saude: None,
            ultimo_historico_push: None,
            salvar_pendente: None,
            bandeja: None,
            proximo: Instant::now(),
        }
    }

    pub fn definir_bandeja(&mut self, h: ksni::Handle<Bandeja>) {
        self.bandeja = Some(h);
    }

    /// Idioma efetivo (sobreposição de sessão, depois configuração, depois LANG).
    fn idioma(&self) -> Idioma {
        let config = match self.sobre.idioma.as_deref() {
            Some("pt-BR") => "pt_BR",
            Some("en") => "en",
            _ => self.cfg.language.as_str(),
        };
        idioma_efetivo(config, &std::env::var("LANG").unwrap_or_default())
    }

    /// Configuração que a UI deve usar (com sobreposições de sessão).
    fn cfg_efetiva(&self) -> Config {
        let mut c = self.cfg.clone();
        match self.sobre.tema.as_deref() {
            Some("light") => c.theme = ThemeMode::Light,
            Some("dark") => c.theme = ThemeMode::Dark,
            Some("system") => c.theme = ThemeMode::System,
            _ => {}
        }
        if let Some(idioma) = &self.sobre.idioma {
            c.language = match idioma.as_str() {
                "pt-BR" => "pt_BR".into(),
                outro => outro.to_owned(),
            };
        }
        c
    }

    /// Laço principal.
    pub async fn executar(mut self) {
        self.iniciar_assinaturas().await;
        self.enviar_config();
        self.enviar_regras();
        self.enviar_perfis();
        self.coletar().await;
        self.enviar_historico();

        let mut ticker_salvar = tokio::time::interval(Duration::from_millis(500));
        loop {
            let agora = Instant::now();
            let espera = self.proximo.max(agora);
            tokio::select! {
                Some(cmd) = self.cmd_rx.recv() => self.tratar_comando(cmd).await,
                Some(ev) = self.helper_rx.recv() => self.tratar_helper(ev).await,
                Some(ev) = self.interno_rx.recv() => self.tratar_interno(ev).await,
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(espera)) => {
                    self.coletar().await;
                    let intervalo = self.intervalo_coleta();
                    self.proximo = Instant::now() + intervalo;
                }
                _ = self.visibilidade.acordar.notified() => {
                    self.proximo = Instant::now();
                }
                _ = ticker_salvar.tick() => self.salvar_se_preciso().await,
            }
        }
    }

    fn intervalo_coleta(&self) -> Duration {
        let visivel = self
            .visibilidade
            .visivel
            .load(std::sync::atomic::Ordering::Relaxed);
        let segundos = if visivel {
            self.cfg.poll_visible_secs
        } else {
            self.cfg.poll_hidden_secs
        };
        Duration::from_secs(segundos.clamp(2, 300))
    }

    /// Perfil de energia (sinal do PPD) e eventos do helper chegam aqui.
    async fn iniciar_assinaturas(&mut self) {
        let Some(ppd) = self.ppd.clone() else {
            return;
        };
        let Ok(stream) = ppd.watch_active().await else {
            return;
        };
        let tx = self.interno_tx.clone();
        tokio::spawn(async move {
            let mut stream = Box::pin(stream);
            while let Some(perfil) = stream.next().await {
                if tx.send(Interno::Ppd(perfil)).is_err() {
                    break;
                }
            }
        });
    }

    async fn tratar_helper(&mut self, ev: EvHelper) {
        match ev {
            EvHelper::Ajuste => self.visibilidade.acordar.notify_one(),
            EvHelper::Viagem(ate) => {
                self.enlace.viagem_ate = ate;
                self.enviar_vivo();
            }
            EvHelper::Dono(true) => {
                self.enlace.tentar(true).await;
                self.visibilidade.acordar.notify_one();
            }
            EvHelper::Dono(false) => {
                self.enlace.desconectar();
                self.visibilidade.acordar.notify_one();
            }
        }
    }

    async fn tratar_interno(&mut self, ev: Interno) {
        match ev {
            Interno::Ppd(perfil) => {
                if let Some(v) = self.ultimo.as_mut() {
                    v.perfil = Some(perfil);
                }
                self.enviar_vivo();
            }
            Interno::Concluida {
                acao,
                erro,
                sucesso,
            } => {
                let idioma = self.idioma();
                let estado = &mut self.acoes[acao.indice()];
                estado.busy = false;
                match erro {
                    Some(msg) => {
                        estado.erro = msg.clone();
                        let texto = format!("{}: {msg}", acao.nome(idioma));
                        self.toast(Tipo::Erro, texto);
                    }
                    None => {
                        estado.erro.clear();
                        if let Some(texto) = sucesso {
                            self.toast(Tipo::Sucesso, texto);
                        }
                    }
                }
                self.enviar_vivo();
                self.visibilidade.acordar.notify_one();
            }
        }
    }

    async fn tratar_comando(&mut self, cmd: Cmd) {
        let idioma = self.idioma();
        match cmd {
            Cmd::PaginaSelecionada => self.enviar_historico(),
            Cmd::Atualizar => self.visibilidade.acordar.notify_one(),
            Cmd::HelperTentar => {
                self.enlace.tentar(true).await;
                self.enviar_vivo();
            }
            Cmd::ModoCarga(modo) => {
                let valores = if self.caps.charge_types.is_empty() {
                    vec![(
                        SettingKey::ConservationMode,
                        if modo == "Long_Life" { "1" } else { "0" }.to_owned(),
                    )]
                } else {
                    vec![(SettingKey::ChargeType, modo.clone())]
                };
                let sucesso = t(
                    idioma,
                    &format!("Modo de carga: {modo}"),
                    &format!("Charge mode: {modo}"),
                );
                self.acao_helper(Acao::ChargeMode, valores, sucesso);
            }
            Cmd::Conservacao(ligado) => {
                let valores = if self.caps.charge_types.is_empty() {
                    vec![(
                        SettingKey::ConservationMode,
                        if ligado { "1" } else { "0" }.to_owned(),
                    )]
                } else {
                    let modo = if ligado { "Long_Life" } else { "Standard" };
                    vec![(SettingKey::ChargeType, modo.to_owned())]
                };
                let sucesso = t(idioma, "Conservação atualizada", "Conservation updated");
                self.acao_helper(Acao::Conservation, valores, sucesso);
            }
            Cmd::Viagem { ate_encher, horas } => {
                let horas = if ate_encher { 0 } else { horas.max(0) as u32 };
                let sucesso = t(idioma, "Modo viagem ativado", "Travel mode on");
                self.acao_viagem(Some(horas), Acao::Travel, sucesso);
            }
            Cmd::CancelarViagem => {
                let sucesso = t(idioma, "Modo viagem cancelado", "Travel mode cancelled");
                self.acao_viagem(None, Acao::Travel, sucesso);
            }
            Cmd::PerfilEnergia(perfil) => self.acao_perfil_energia(perfil, idioma),
            Cmd::Epp(valor) => {
                let sucesso = t(
                    idioma,
                    "Preferência de energia alterada",
                    "Energy preference changed",
                );
                self.acao_helper(Acao::Epp, vec![(SettingKey::CpuEpp, valor)], sucesso);
            }
            Cmd::Turbo(ligado) => {
                let valor = if ligado { "0" } else { "1" };
                let sucesso = t(idioma, "Turbo atualizado", "Turbo updated");
                self.acao_helper(
                    Acao::Turbo,
                    vec![(SettingKey::CpuNoTurbo, valor.into())],
                    sucesso,
                );
            }
            Cmd::TetoDesempenho(v) => {
                let sucesso = t(
                    idioma,
                    "Teto de desempenho aplicado",
                    "Performance cap applied",
                );
                self.acao_helper(
                    Acao::PerfCap,
                    vec![(SettingKey::CpuMaxPerfPct, v.to_string())],
                    sucesso,
                );
            }
            Cmd::FnLock(ligado) => {
                let sucesso = t(idioma, "Fn Lock atualizado", "Fn Lock updated");
                self.acao_helper(
                    Acao::FnLock,
                    vec![(SettingKey::FnLock, bit(ligado))],
                    sucesso,
                );
            }
            Cmd::Camera(ligado) => {
                let sucesso = t(idioma, "Câmera atualizada", "Camera updated");
                self.acao_helper(
                    Acao::Camera,
                    vec![(SettingKey::CameraPower, bit(ligado))],
                    sucesso,
                );
            }
            Cmd::UsbCarregamento(ligado) => {
                let sucesso = t(
                    idioma,
                    "Carregamento USB atualizado",
                    "USB charging updated",
                );
                self.acao_helper(
                    Acao::UsbCharging,
                    vec![(SettingKey::UsbCharging, bit(ligado))],
                    sucesso,
                );
            }
            Cmd::LuzTeclado(nivel) => self.acao_luz_teclado(nivel, idioma),
            Cmd::Brilho(pct) => self.acao_brilho(pct, idioma),
            Cmd::Faixa(faixa) => {
                self.faixa = faixa;
                self.enviar_historico();
            }
            Cmd::RegraSalvar(ui) => self.salvar_regra(ui, idioma),
            Cmd::RegraExcluir(id) => {
                self.cfg.rules.retain(|r| r.id != id);
                self.aplicar_regras();
            }
            Cmd::RegraHabilitar(id, ligado) => {
                if let Some(r) = self.cfg.rules.iter_mut().find(|r| r.id == id) {
                    r.enabled = ligado;
                }
                self.aplicar_regras();
            }
            Cmd::PerfilSalvar(ui) => self.salvar_perfil(ui, idioma),
            Cmd::PerfilExcluir(id) => {
                self.cfg.profiles.retain(|p| p.id != id);
                if self.perfil_ativo.as_deref() == Some(id.as_str()) {
                    self.perfil_ativo = None;
                }
                self.enviar_perfis();
                self.marcar_salvar();
            }
            Cmd::PerfilAtivar(id) => self.aplicar_perfil_usuario(&id, idioma).await,
            Cmd::AjusteTexto(chave, valor) => self.ajuste_texto(&chave, &valor),
            Cmd::AjusteBool(chave, valor) => self.ajuste_bool(&chave, valor),
            Cmd::AjusteInt(chave, valor) => self.ajuste_int(&chave, valor),
            Cmd::CopiarFicha => {
                let ficha = self.ficha();
                self.copiar(ficha, idioma);
            }
            Cmd::Janela(j) => self.enviar(MsgUi::Janela(j)),
        }
    }

    // ---------- Coleta ----------

    /// Um ciclo completo: leituras, envio para a UI, histórico, regras e alertas.
    async fn coletar(&mut self) {
        let idioma = self.idioma();
        self.enlace.tentar(false).await;
        if self.enlace.conectado() {
            self.enlace.atualizar_viagem().await;
        }

        // SSID só no ciclo lento: consulta o NetworkManager.
        let precisa_ssid =
            self.wifi && self.ssid_lido.is_none_or(|t| t.elapsed() >= INTERVALO_SSID);
        if let (true, Some(bus)) = (precisa_ssid, &self.sistema_bus) {
            self.ssid = network::current_ssid(bus).await.ok().flatten();
            self.ssid_lido = Some(Instant::now());
        }

        let mut snap = snapshot::read_snapshot(&self.raiz, &self.caps);
        if let Some(perfil) = self.perfil_atual().await {
            snap.power_profile = Some(perfil);
        }
        let limiar = self.cfg.notifications.weak_charger_below_w;
        snap.charger = usbc::summarize(&self.raiz, snap.battery.as_ref(), &snap.usbc, limiar);
        snap.verdict = snap.charger.verdict;
        let dispositivos = ler_dispositivos(&self.raiz);

        let vivo = Vivo {
            caps: self.caps_montado(),
            snapshot: snap.clone(),
            perfil: snap.power_profile,
            perfil_ppd: self.ppd.is_some(),
            helper: self.helper_vivo(idioma),
            dispositivos,
            sistema: self.sistema.clone(),
            acoes: self.acoes.clone(),
            idioma,
            wifi: self.wifi,
        };
        self.ultimo = Some(vivo.clone());
        self.enviar(MsgUi::Vivo(Box::new(vivo)));

        let agora = Instant::now();
        let agora_ts = agora_unix();
        self.gravar_amostra(&snap, agora, agora_ts);
        self.avaliar_regras(&snap, idioma).await;
        self.avaliar_alertas(&snap, idioma, agora);

        if self
            .ultimo_historico_push
            .is_none_or(|t| t.elapsed() >= INTERVALO_HISTORICO_UI)
        {
            self.enviar_historico();
        }
    }

    /// Capacidades para a UI. `power_profiles_daemon` reflete o cliente conectado agora.
    fn caps_montado(&self) -> Capabilities {
        let mut c = self.caps.clone();
        c.power_profiles_daemon = self.ppd.is_some();
        c
    }

    fn helper_vivo(&self, idioma: Idioma) -> crate::model::HelperVivo {
        crate::model::HelperVivo {
            estado: self.enlace.estado,
            versao: self.enlace.versao.clone(),
            mensagem: self.enlace.mensagem(idioma),
            viagem_ate: self.enlace.viagem_ate,
        }
    }

    async fn perfil_atual(&self) -> Option<PowerProfile> {
        if let Some(ppd) = &self.ppd {
            return ppd.active().await.ok();
        }
        power::read_platform_profile(&self.raiz).and_then(|p| PowerProfile::from_ppd_name(&p))
    }

    /// Grava amostra do histórico no intervalo configurado e a saúde uma vez por dia.
    fn gravar_amostra(&mut self, snap: &Snapshot, agora: Instant, agora_ts: i64) {
        let guarda = self.historico.lock().unwrap_or_else(|e| e.into_inner());
        let Some(hist) = guarda.as_ref() else {
            return;
        };
        let intervalo = Duration::from_secs(self.cfg.history_interval_secs.max(1));
        let devida = self
            .ultima_amostra
            .is_none_or(|t| agora.duration_since(t) >= intervalo);
        if let (true, Some(b)) = (devida, snap.battery.as_ref()) {
            let amostra = history::Sample {
                ts: agora_ts,
                percent: b.percent,
                power_w: b.power_w,
                cpu_temp_c: thermal::cpu_package(&snap.sensors),
                ac_online: b.ac_online,
            };
            if let Err(e) = hist.insert(&amostra) {
                tracing::warn!(erro = %e, "falha ao gravar amostra");
            }
            self.ultima_amostra = Some(agora);
            // Amostra nova: a UI deve receber o histórico já nesta coleta.
            self.ultimo_historico_push = None;
        }
        let dia = history::day_of(agora_ts);
        let saude_nova = self.ultimo_dia_saude != Some(dia);
        let registrar_saude = match (saude_nova, snap.battery.as_ref()) {
            (true, Some(b)) => hist
                .record_health(dia, b.health_percent, b.cycle_count)
                .is_ok(),
            _ => false,
        };
        if registrar_saude {
            self.ultimo_dia_saude = Some(dia);
        }
    }

    async fn avaliar_regras(&mut self, snap: &Snapshot, idioma: Idioma) {
        let ctx = RuleContext {
            ac_online: snap.charger.connected,
            battery_percent: snap.battery.as_ref().map(|b| b.percent),
            ssid: self.ssid.clone(),
            cpu_temp: thermal::cpu_package(&snap.sensors),
        };
        for (id, acoes) in self.motor.evaluate(&ctx) {
            let nome = self
                .cfg
                .rules
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.name.clone())
                .unwrap_or(id);
            for acao in acoes {
                self.executar_acao_regra(acao, &nome, idioma).await;
            }
        }
    }

    async fn executar_acao_regra(&mut self, acao: Action, nome: &str, idioma: Idioma) {
        match acao {
            Action::SetPowerProfile { profile } => {
                if let Some(ppd) = self.ppd.clone() {
                    tokio::spawn(async move {
                        if let Err(e) = ppd.set_active(profile).await {
                            tracing::warn!(erro = %e, "regra: falha ao trocar o perfil de energia");
                        }
                    });
                }
            }
            Action::SetSetting { key, value } => {
                let fut = escrita_helper(self.enlace.proxy(), key, value, idioma);
                tokio::spawn(async move {
                    if let Err(e) = fut.await {
                        tracing::warn!(erro = %e, "regra: falha ao aplicar ajuste");
                    }
                });
            }
            Action::ApplyProfile { id } => self.aplicar_perfil_usuario(&id, idioma).await,
            Action::Notify { message } => {
                let titulo = format!("RustVoltage · {nome}");
                crate::notify::enviar(titulo, message);
            }
        }
    }

    /// Alertas com histerese; a temperatura só conta depois de 30 s seguidos acima do limite.
    fn avaliar_alertas(&mut self, snap: &Snapshot, idioma: Idioma, agora: Instant) {
        let cfg = self.cfg.notifications.clone();
        let sensores = temperaturas_sustentadas(
            &snap.sensors,
            cfg.temp_high_celsius,
            &mut self.quente_desde,
            agora,
            ATRASO_TEMPERATURA,
        );
        // Potência só para a mensagem: 0 quando o carregador não informa (modo padrão ou 1,5 A).
        let potencia = snap
            .charger
            .negotiated_w
            .or(snap.charger.charging_power_w)
            .unwrap_or(0.0);
        let verdict = snap.charger.verdict;
        let alertas =
            self.alertas
                .evaluate(&cfg, snap.battery.as_ref(), &sensores, verdict, potencia);
        for alerta in alertas {
            let (titulo, corpo) = texto_alerta(&alerta, idioma);
            crate::notify::enviar(titulo, corpo);
        }
    }

    // ---------- Histórico ----------

    fn enviar_historico(&mut self) {
        self.ultimo_historico_push = Some(Instant::now());
        let guarda = self.historico.lock().unwrap_or_else(|e| e.into_inner());
        let Some(hist) = guarda.as_ref() else {
            self.enviar(MsgUi::Historico(Box::new(HistoricoVivo {
                faixa: self.faixa.clone(),
                ..Default::default()
            })));
            return;
        };
        let agora = agora_unix();
        let (segundos, pontos) = match self.faixa.as_str() {
            "7d" => (7 * 86_400, 168),
            "30d" => (30 * 86_400, 120),
            _ => (86_400, 144),
        };
        let de = agora - segundos;
        let amostras = hist.downsample(de, agora, pontos).unwrap_or_default();
        let total = hist.range(de, agora).map(|v| v.len()).unwrap_or(0);
        let rotulo = |ts: i64| rotulo_hora(ts);
        let bat: Vec<(i64, f64)> = amostras
            .iter()
            .map(|s| (s.ts, f64::from(s.percent)))
            .collect();
        let pot: Vec<(i64, f64)> = amostras
            .iter()
            .map(|s| (s.ts, f64::from(s.power_w)))
            .collect();
        let temp: Vec<(i64, f64)> = amostras
            .iter()
            .filter_map(|s| s.cpu_temp_c.map(|t| (s.ts, f64::from(t))))
            .collect();
        let maior_pot = pot.iter().map(|p| p.1).fold(30.0_f64, f64::max);
        let maior_temp = temp.iter().map(|p| p.1).fold(90.0_f64, f64::max);
        let saude: Vec<(i64, f64)> = hist
            .health_trend()
            .unwrap_or_default()
            .iter()
            .map(|p| (p.day * 86_400, f64::from(p.health_percent)))
            .collect();
        let vivo = HistoricoVivo {
            faixa: self.faixa.clone(),
            bateria: serie(&bat, 0.0, 100.0, " %", rotulo),
            potencia: serie(&pot, 0.0, maior_pot, " W", rotulo),
            temperatura: serie(&temp, 30.0, maior_temp, " °C", rotulo),
            saude: serie(&saude, 90.0, 100.0, " %", rotulo),
            amostras: total as i32,
        };
        self.enviar(MsgUi::Historico(Box::new(vivo)));
    }

    // ---------- Ações de hardware ----------

    /// Escreve uma ou mais chaves no helper, em tarefa própria (a escrita pode esperar senha).
    fn acao_helper(&mut self, acao: Acao, valores: Vec<(SettingKey, String)>, sucesso: String) {
        let idioma = self.idioma();
        let proxy = self.enlace.proxy();
        let fut = async move {
            for (key, valor) in valores {
                escrita_helper(proxy.clone(), key, valor, idioma).await?;
            }
            Ok::<(), String>(())
        };
        self.disparar(acao, fut, sucesso);
    }

    fn acao_viagem(&mut self, horas: Option<u32>, acao: Acao, sucesso: String) {
        let idioma = self.idioma();
        let proxy = self.enlace.proxy();
        let fut = async move {
            let p = proxy.ok_or_else(|| mensagem_helper_ausente(idioma))?;
            let r = match horas {
                Some(h) => p.start_travel_mode(h).await,
                None => p.stop_travel_mode().await,
            };
            r.map_err(|e| friendly_error(&e))
        };
        self.disparar(acao, fut, sucesso);
    }

    fn acao_perfil_energia(&mut self, perfil: PowerProfile, idioma: Idioma) {
        let Some(ppd) = self.ppd.clone() else {
            let msg = t(
                idioma,
                "Perfis de energia indisponíveis neste sistema.",
                "Power profiles are not available on this system.",
            );
            self.acoes[Acao::PowerProfile.indice()].erro = msg.clone();
            self.toast(Tipo::Erro, msg);
            self.enviar_vivo();
            return;
        };
        let sucesso = t(
            idioma,
            "Perfil de energia alterado",
            "Power profile changed",
        );
        let fut = async move { ppd.set_active(perfil).await.map_err(|e| e.to_string()) };
        self.disparar(Acao::PowerProfile, fut, sucesso);
    }

    fn acao_luz_teclado(&mut self, nivel: i32, idioma: Idioma) {
        let Some(bus) = self.sistema_bus.clone() else {
            return self.falha_sem_barramento(Acao::KbdBacklight, idioma);
        };
        let Some(kbd) = self.brilho_atual(|s| s.kbd.clone()) else {
            return;
        };
        let valor = nivel.max(0) as u32;
        let pct = (valor * 100).checked_div(kbd.max).unwrap_or(0);
        let sucesso = t(
            idioma,
            "Luz do teclado ajustada",
            "Keyboard backlight adjusted",
        );
        let fut = async move {
            display::set_brightness(&bus, &kbd, valor)
                .await
                .map_err(|e| e.to_string())?;
            // Mostra o OSD do Noctalia quando ele está no PATH. Falhas são ignoradas.
            if let Some(caminho) = achar_no_path("noctalia") {
                let _ = tokio::task::spawn_blocking(move || {
                    std::process::Command::new(caminho)
                        .args(["msg", "keyboard-backlight-osd", &pct.to_string()])
                        .status()
                })
                .await;
            }
            Ok(())
        };
        self.disparar(Acao::KbdBacklight, fut, sucesso);
    }

    fn acao_brilho(&mut self, pct: i32, idioma: Idioma) {
        let Some(bus) = self.sistema_bus.clone() else {
            return self.falha_sem_barramento(Acao::Brightness, idioma);
        };
        let Some(tela) = self.brilho_atual(|s| s.display.clone()) else {
            return;
        };
        let pct = pct.clamp(0, 100) as u32;
        let valor = if tela.max > 0 {
            pct * tela.max / 100
        } else {
            pct
        };
        let sucesso = t(idioma, "Brilho ajustado", "Brightness adjusted");
        let fut = async move {
            display::set_brightness(&bus, &tela, valor)
                .await
                .map_err(|e| e.to_string())
        };
        self.disparar(Acao::Brightness, fut, sucesso);
    }

    fn brilho_atual(
        &mut self,
        pegar: impl Fn(&Snapshot) -> Option<Brightness>,
    ) -> Option<Brightness> {
        let dispositivo = self.ultimo.as_ref().and_then(|v| pegar(&v.snapshot));
        if dispositivo.is_none() {
            let idioma = self.idioma();
            let msg = t(
                idioma,
                "Dispositivo de brilho não encontrado.",
                "Brightness device not found.",
            );
            self.toast(Tipo::Erro, msg);
        }
        dispositivo
    }

    fn falha_sem_barramento(&mut self, acao: Acao, idioma: Idioma) {
        let msg = t(
            idioma,
            "Barramento do sistema indisponível.",
            "System bus unavailable.",
        );
        self.acoes[acao.indice()].erro = msg.clone();
        self.toast(Tipo::Erro, msg);
        self.enviar_vivo();
    }

    /// Roda `fut` em tarefa própria, com o ocupado da ação ligado até o fim.
    fn disparar<F>(&mut self, acao: Acao, fut: F, sucesso: String)
    where
        F: Future<Output = Result<(), String>> + Send + 'static,
    {
        let estado = &mut self.acoes[acao.indice()];
        estado.busy = true;
        estado.erro.clear();
        let tx = self.interno_tx.clone();
        tokio::spawn(async move {
            let resultado = fut.await;
            let (erro, sucesso) = match resultado {
                Ok(()) => (None, Some(sucesso)),
                Err(e) => (Some(e), None),
            };
            let _ = tx.send(Interno::Concluida {
                acao,
                erro,
                sucesso,
            });
        });
        self.enviar_vivo();
    }

    // ---------- Regras, perfis e configuração ----------

    fn salvar_regra(&mut self, ui: RegraUi, idioma: Idioma) {
        let id_existente = ui.id.clone();
        let existente = self
            .cfg
            .rules
            .iter()
            .find(|r| r.id == id_existente)
            .cloned();
        let mut ui = ui;
        if ui.id.is_empty() {
            ui.id = nova_id("regra");
        }
        match convert::regra_de_ui(&ui, existente.as_ref()) {
            Ok(regra) => {
                match self.cfg.rules.iter().position(|r| r.id == ui.id) {
                    Some(i) => self.cfg.rules[i] = regra,
                    None => self.cfg.rules.push(regra),
                }
                self.acoes[Acao::RuleSave.indice()].erro.clear();
                self.toast(Tipo::Sucesso, t(idioma, "Regra salva", "Rule saved"));
                self.aplicar_regras();
            }
            Err(msg) => {
                self.acoes[Acao::RuleSave.indice()].erro = msg;
                self.enviar_vivo();
            }
        }
    }

    fn aplicar_regras(&mut self) {
        self.motor.set_rules(self.cfg.rules.clone());
        self.enviar_regras();
        self.marcar_salvar();
        self.enviar_vivo();
    }

    fn salvar_perfil(&mut self, ui: PerfilUi, idioma: Idioma) {
        let mut ui = ui;
        let existente = self.cfg.profiles.iter().find(|p| p.id == ui.id).cloned();
        if ui.id.is_empty() {
            ui.id = nova_id("perfil");
        }
        match convert::perfil_de_ui(&ui, existente.as_ref()) {
            Ok(perfil) => {
                match self.cfg.profiles.iter().position(|p| p.id == perfil.id) {
                    Some(i) => self.cfg.profiles[i] = perfil,
                    None => self.cfg.profiles.push(perfil),
                }
                self.acoes[Acao::ProfileSave.indice()].erro.clear();
                self.toast(Tipo::Sucesso, t(idioma, "Perfil salvo", "Profile saved"));
                self.enviar_perfis();
                self.marcar_salvar();
            }
            Err(msg) => {
                self.acoes[Acao::ProfileSave.indice()].erro = msg;
                self.enviar_vivo();
            }
        }
    }

    /// Aplica um perfil do usuário: PPD, brilho e teclado (logind) e ajustes do helper.
    async fn aplicar_perfil_usuario(&mut self, id: &str, idioma: Idioma) {
        let Some(perfil) = self.cfg.profiles.iter().find(|p| p.id == id).cloned() else {
            self.toast(
                Tipo::Erro,
                t(idioma, "Perfil não encontrado", "Profile not found"),
            );
            return;
        };
        if let (Some(ppd), Some(pp)) = (self.ppd.clone(), perfil.power_profile) {
            tokio::spawn(async move {
                let _ = ppd.set_active(pp).await;
            });
        }
        if let (Some(bus), Some(pct), Some(tela)) = (
            self.sistema_bus.clone(),
            perfil.display_brightness_pct,
            self.ultimo
                .as_ref()
                .and_then(|v| v.snapshot.display.clone()),
        ) {
            let valor = if tela.max > 0 {
                u32::from(pct) * tela.max / 100
            } else {
                u32::from(pct)
            };
            tokio::spawn(async move {
                let _ = display::set_brightness(&bus, &tela, valor).await;
            });
        }
        if let (Some(bus), Some(nivel), Some(kbd)) = (
            self.sistema_bus.clone(),
            perfil.kbd_backlight,
            self.ultimo.as_ref().and_then(|v| v.snapshot.kbd.clone()),
        ) {
            tokio::spawn(async move {
                let _ = display::set_brightness(&bus, &kbd, nivel).await;
            });
        }
        for (key, valor) in perfil.settings.iter().cloned() {
            let fut = escrita_helper(self.enlace.proxy(), key, valor, idioma);
            tokio::spawn(async move {
                if let Err(e) = fut.await {
                    tracing::warn!(erro = %e, "perfil: falha ao aplicar ajuste");
                }
            });
        }
        self.perfil_ativo = Some(perfil.id.clone());
        self.enviar_perfis();
        let texto = t(
            idioma,
            &format!("Perfil \"{}\" aplicado", perfil.name),
            &format!("Profile \"{}\" applied", perfil.name),
        );
        self.toast(Tipo::Sucesso, texto);
    }

    fn ajuste_texto(&mut self, chave: &str, valor: &str) {
        match chave {
            "theme" => {
                self.cfg.theme = match valor {
                    "light" => ThemeMode::Light,
                    "dark" => ThemeMode::Dark,
                    _ => ThemeMode::System,
                }
            }
            "language" => {
                self.cfg.language = match valor {
                    "pt-BR" => "pt_BR".into(),
                    "en" => "en".into(),
                    _ => String::new(),
                }
            }
            _ => return,
        }
        self.depois_de_ajuste();
    }

    fn ajuste_bool(&mut self, chave: &str, valor: bool) {
        match chave {
            "advanced" => self.cfg.advanced_mode = valor,
            "start-minimized" => self.cfg.start_minimized_to_tray = valor,
            "close-to-tray" => self.cfg.close_to_tray = valor,
            "notify-enabled" => self.cfg.notifications.enabled = valor,
            _ => return,
        }
        self.depois_de_ajuste();
    }

    fn ajuste_int(&mut self, chave: &str, valor: i32) {
        let v = valor.max(0) as u64;
        match chave {
            "refresh-visible-s" => self.cfg.poll_visible_secs = v.clamp(2, 10),
            "refresh-hidden-s" => self.cfg.poll_hidden_secs = v.clamp(30, 120),
            "history-days" => self.cfg.history_retention_days = v.clamp(7, 365) as u32,
            "notify-low-battery" => {
                self.cfg.notifications.battery_low_percent = v.clamp(5, 50) as u8
            }
            "notify-high-temp" => {
                self.cfg.notifications.temp_high_celsius = v.clamp(60, 100) as f32
            }
            "notify-weak-charger" => {
                self.cfg.notifications.weak_charger_below_w = v.clamp(20, 100) as f32
            }
            "notify-cycles" => self.cfg.notifications.cycles_warn_above = v.clamp(100, 1000) as u32,
            _ => return,
        }
        self.depois_de_ajuste();
    }

    fn depois_de_ajuste(&mut self) {
        self.enviar_config();
        self.marcar_salvar();
        self.visibilidade.acordar.notify_one();
    }

    fn marcar_salvar(&mut self) {
        self.salvar_pendente = Some(Instant::now());
    }

    /// Grava a configuração 500 ms depois da última mudança (debounce).
    async fn salvar_se_preciso(&mut self) {
        let Some(desde) = self.salvar_pendente else {
            return;
        };
        if desde.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.salvar_pendente = None;
        let cfg = self.cfg.clone();
        let resultado = tokio::task::spawn_blocking(move || config::save(&cfg)).await;
        match resultado {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => self.erro_salvar(e.to_string()),
            Err(e) => self.erro_salvar(e.to_string()),
        }
    }

    fn erro_salvar(&mut self, detalhe: String) {
        let idioma = self.idioma();
        let msg = t(
            idioma,
            &format!("Não consegui gravar a configuração: {detalhe}"),
            &format!("Could not save the settings: {detalhe}"),
        );
        self.acoes[Acao::Settings.indice()].erro = msg.clone();
        self.toast(Tipo::Erro, msg);
        self.enviar_vivo();
    }

    /// Ficha do sistema em texto simples, para colar em suporte.
    fn ficha(&self) -> String {
        let s = &self.sistema;
        format!(
            "Modelo: {} {}\nBIOS: {} {}\nCPU: {}\nMemória: {} MB\nKernel: {}\nSistema: {}\nNome do computador: {}\nRustVoltage: {}\n",
            s.vendor,
            if s.product_version.is_empty() {
                &s.product_name
            } else {
                &s.product_version
            },
            s.bios_vendor,
            s.bios_version,
            s.cpu_model,
            s.memory_total_mb,
            s.kernel,
            s.os_pretty_name,
            s.hostname,
            env!("CARGO_PKG_VERSION"),
        )
    }

    fn copiar(&mut self, texto: String, idioma: Idioma) {
        let ok = std::process::Command::new("wl-copy")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut filho| {
                use std::io::Write;
                if let Some(mut entrada) = filho.stdin.take() {
                    entrada.write_all(texto.as_bytes())?;
                }
                filho.wait().map(|_| ())
            })
            .is_ok();
        if ok {
            self.toast(
                Tipo::Sucesso,
                t(idioma, "Informações copiadas", "Information copied"),
            );
        } else {
            self.toast(
                Tipo::Erro,
                t(
                    idioma,
                    "Não consegui copiar (wl-copy indisponível).",
                    "Could not copy (wl-copy unavailable).",
                ),
            );
        }
    }

    // ---------- Envio para a UI ----------

    fn enviar(&self, msg: MsgUi) {
        (self.saida)(msg);
    }

    fn toast(&self, tipo: Tipo, texto: String) {
        self.enviar(MsgUi::Toast(tipo, texto));
    }

    fn enviar_vivo(&self) {
        if let Some(v) = self.ultimo.as_ref() {
            let mut v = v.clone();
            v.acoes = self.acoes.clone();
            v.perfil_ppd = self.ppd.is_some();
            self.enviar(MsgUi::Vivo(Box::new(v)));
        }
    }

    fn enviar_config(&self) {
        let efetiva = self.cfg_efetiva();
        self.enviar(MsgUi::Config(Box::new(efetiva), self.idioma()));
        self.atualizar_bandeja();
    }

    fn enviar_regras(&self) {
        self.enviar(MsgUi::Regras(self.cfg.rules.clone()));
    }

    fn enviar_perfis(&self) {
        self.enviar(MsgUi::Perfis {
            perfis: self.cfg.profiles.clone(),
            ativo: self.perfil_ativo.clone(),
        });
        self.atualizar_bandeja();
    }

    /// Estado resumido para o menu e o tooltip da bandeja.
    fn atualizar_bandeja(&self) {
        let Some(handle) = self.bandeja.clone() else {
            return;
        };
        let dados = self.ultimo.clone();
        let perfis: Vec<(String, String)> = self
            .cfg
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let ativo = self.perfil_ativo.clone();
        let idioma = self.idioma();
        let carga_modos = self.caps.charge_types.clone();
        let viagem = self.enlace.viagem_ate;
        let helper_ok = self.enlace.estado == crate::model::EstadoHelper::Ok;
        tokio::spawn(async move {
            handle
                .update(|b| {
                    b.estado = crate::tray::EstadoBandeja {
                        idioma,
                        percentual: dados
                            .as_ref()
                            .and_then(|v| {
                                v.snapshot
                                    .battery
                                    .as_ref()
                                    .map(|bat| bat.percent.round() as i32)
                            })
                            .unwrap_or(-1),
                        carregando: dados
                            .as_ref()
                            .and_then(|v| v.snapshot.battery.as_ref().map(|bat| bat.status))
                            .map(|s| s == ChargeStatus::Charging)
                            .unwrap_or(false),
                        perfil: dados.as_ref().and_then(|v| v.perfil),
                        perfil_ppd: dados.as_ref().is_some_and(|v| v.perfil_ppd),
                        modos_carga: carga_modos,
                        modo_atual: dados.as_ref().and_then(|v| {
                            v.snapshot
                                .battery
                                .as_ref()
                                .and_then(|bat| bat.charge_type.clone())
                        }),
                        viagem_ativa: viagem != 0,
                        perfis,
                        perfil_ativo: ativo,
                        helper_ok,
                    };
                })
                .await;
        });
    }
}

// ---------- Auxiliares ----------

fn bit(ligado: bool) -> String {
    if ligado { "1" } else { "0" }.to_owned()
}

fn mensagem_helper_ausente(idioma: Idioma) -> String {
    idioma
        .t(MSG_HELPER_AUSENTE, "The privileged helper is not running.")
        .to_owned()
}

/// Escrita de um ajuste no helper: valida antes (sem tocar no barramento se o valor é ruim).
async fn escrita_helper(
    proxy: Option<rv_core::helper::HelperProxy<'static>>,
    key: SettingKey,
    valor: String,
    idioma: Idioma,
) -> Result<(), String> {
    let valor = key.validate(&valor).map_err(|e| e.to_string())?;
    let p = proxy.ok_or_else(|| mensagem_helper_ausente(idioma))?;
    p.set(key.as_str(), &valor)
        .await
        .map_err(|e| friendly_error(&e))
}

fn texto_alerta(alerta: &Alert, idioma: Idioma) -> (String, String) {
    let titulo = "RustVoltage".to_owned();
    let corpo = match alerta {
        Alert::BatteryLow(p) => t(
            idioma,
            &format!("Bateria baixa: {p}%."),
            &format!("Low battery: {p}%."),
        ),
        Alert::BatteryFull => t(idioma, "Bateria cheia.", "Battery full."),
        Alert::TempHigh { label, celsius } => t(
            idioma,
            &format!("{label} em {celsius:.0} °C, acima do limite."),
            &format!("{label} at {celsius:.0} °C, above the limit."),
        ),
        Alert::WeakCharger { watts } if *watts > 0.0 => t(
            idioma,
            &format!("Carregador fraco: {watts:.0} W."),
            &format!("Weak charger: {watts:.0} W."),
        ),
        Alert::WeakCharger { .. } => t(
            idioma,
            "Carregador fraco: a porta não entrega a potência necessária.",
            "Weak charger: the port does not deliver the power needed.",
        ),
        Alert::HighCycles(c) => t(
            idioma,
            &format!("A bateria chegou a {c} ciclos de carga."),
            &format!("The battery reached {c} charge cycles."),
        ),
    };
    (titulo, corpo)
}

/// Dispositivos que não passam pelo `Snapshot` (ideapad_acpi e LED do microfone).
fn ler_dispositivos(raiz: &SysfsRoot) -> DispositivosVivo {
    let dispositivo = raiz.find_ideapad_device();
    let ler = |nome: &str| {
        dispositivo
            .as_ref()
            .and_then(|d| raiz.read_u64(d.join(nome)))
    };
    DispositivosVivo {
        fn_lock: ler("fn_lock").map(|v| v == 1),
        camera: ler("camera_power").map(|v| v == 1),
        usb_charging: ler("usb_charging").map(|v| v == 1),
        fan_mode: ler("fan_mode").map(|v| v.min(255) as u8),
        mic_mute_led: raiz
            .read_u64("/sys/class/leds/platform::micmute/brightness")
            .map(|v| v > 0),
    }
}

fn agora_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Rótulo de horário no fuso local ("dd/mm HH:MM").
fn rotulo_hora(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%d/%m %H:%M").to_string())
        .unwrap_or_default()
}

/// Identificador novo e legível para regras e perfis criados pela UI.
fn nova_id(prefixo: &str) -> String {
    format!(
        "{prefixo}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}

/// Caminho do executável no PATH, se existir.
fn achar_no_path(nome: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH")?
        .to_string_lossy()
        .split(':')
        .map(|dir| std::path::Path::new(dir).join(nome))
        .find(|p| p.is_file())
}
