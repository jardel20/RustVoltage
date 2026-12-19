//! Interface D-Bus `org.rustvoltage.Helper1`. Fica fina: converte argumentos e
//! chama o [`Engine`]. Toda a regra de negócio está em `engine.rs`.

use std::sync::Arc;

use rv_dbus::{HelperError, SettingKey};
use zbus::message::Header;

use crate::engine::{Caller, Change, Engine, uid_of};

pub struct HelperService {
    engine: Arc<Engine>,
}

impl HelperService {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }
}

fn parse_key(name: &str) -> Result<SettingKey, HelperError> {
    name.parse::<SettingKey>()
        .map_err(|e| HelperError::Unsupported(e.to_string()))
}

async fn caller_of(conn: &zbus::Connection, header: &Header<'_>) -> Caller {
    let sender = header.sender().map(ToString::to_string);
    let uid = match &sender {
        Some(name) => uid_of(conn, name).await,
        None => None,
    };
    Caller { sender, uid }
}

#[zbus::interface(name = "org.rustvoltage.Helper1")]
impl HelperService {
    /// Chaves suportadas nesta máquina.
    async fn capabilities(&self) -> Vec<String> {
        self.engine.capabilities()
    }

    /// Valor atual lido do sysfs.
    async fn get(&self, key: &str) -> Result<String, HelperError> {
        self.engine.read(parse_key(key)?)
    }

    /// Valida, autoriza via polkit, grava e persiste.
    async fn set(
        &self,
        key: &str,
        value: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), HelperError> {
        let key = parse_key(key)?;
        let caller = caller_of(conn, &header).await;
        match self.engine.set(key, value, &caller).await? {
            Change::Applied(applied) => {
                self.engine.notify(Some((key, applied)), false).await;
            }
            Change::Deferred => {}
        }
        Ok(())
    }

    /// Liga o modo viagem por `hours` horas (0 = até a bateria encher).
    async fn start_travel_mode(
        &self,
        hours: u32,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), HelperError> {
        let caller = caller_of(conn, &header).await;
        let applied = self.engine.start_travel(hours, &caller).await?;
        self.engine.notify(applied, true).await;
        Ok(())
    }

    /// Encerra o modo viagem agora e restaura o modo anterior.
    async fn stop_travel_mode(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), HelperError> {
        let caller = caller_of(conn, &header).await;
        if let Some(restored) = self.engine.stop_travel(&caller).await? {
            self.engine.notify(Some(restored), true).await;
        }
        Ok(())
    }

    /// Limite de carga entre 80 e 100 (100 desliga a emulação). Polkit `battery`.
    async fn set_charge_limit(
        &self,
        percent: u8,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), HelperError> {
        let caller = caller_of(conn, &header).await;
        self.engine.set_charge_limit(percent, &caller).await
    }

    /// Limpeza de poeira do ventilador por `seconds` (1..=600), depois volta ao modo anterior.
    async fn start_fan_dust_cleaning(
        &self,
        seconds: u32,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(), HelperError> {
        let caller = caller_of(conn, &header).await;
        self.engine.start_fan_dust_cleaning(seconds, &caller).await
    }

    /// Inicia um teste do Hardware Scan no helper (`memory` ou `disk`). Devolve o id.
    async fn start_diagnostic(
        &self,
        kind: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<String, HelperError> {
        let caller = caller_of(conn, &header).await;
        self.engine.start_diagnostic(kind, &caller).await
    }

    /// Cancela o diagnóstico `id`, se for o que está rodando.
    async fn cancel_diagnostic(&self, id: &str) {
        self.engine.cancel_diagnostic(id);
    }

    /// JSON com os últimos resultados do helper, por tipo.
    async fn last_diagnostics(&self) -> String {
        self.engine.last_diagnostics_json().await
    }

    /// JSON com a saúde SMART dos discos (leitura, sem autenticação).
    async fn ssd_health(&self) -> String {
        self.engine.ssd_health_json().await
    }

    /// Progresso de um diagnóstico em andamento.
    #[zbus(signal)]
    pub async fn diagnostic_progress(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: &str,
        kind: &str,
        percent: u8,
        message: &str,
    ) -> zbus::Result<()>;

    /// Fim de um diagnóstico; `result_json` é um `DiagnosticResult`.
    #[zbus(signal)]
    pub async fn diagnostic_finished(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: &str,
        kind: &str,
        result_json: &str,
    ) -> zbus::Result<()>;

    /// Emitido após cada escrita bem-sucedida.
    #[zbus(signal)]
    pub async fn setting_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        key: &str,
        value: &str,
    ) -> zbus::Result<()>;

    /// Versão do helper.
    #[zbus(property)]
    fn version(&self) -> String {
        crate::VERSION.to_owned()
    }

    /// 0 = inativo; senão o prazo UNIX (u64::MAX = até encher).
    #[zbus(property)]
    fn travel_mode_until(&self) -> u64 {
        self.engine.travel_until()
    }

    /// Limite de carga emulado (80..=99); 0 = desativado.
    #[zbus(property)]
    fn charge_limit(&self) -> u8 {
        self.engine.charge_limit_value()
    }
}
