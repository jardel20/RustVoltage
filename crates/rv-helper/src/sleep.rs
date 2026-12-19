//! Reaplica o estado depois que o sistema volta da suspensão (login1 `PrepareForSleep(false)`).

use std::sync::Arc;

use futures_util::StreamExt;

use crate::engine::Engine;

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;
}

/// Escuta o sinal de suspensão no barramento do sistema e reaplica o estado ao voltar.
/// Só retorna em erro de barramento.
pub async fn listen(system: zbus::Connection, engine: Arc<Engine>) -> zbus::Result<()> {
    let proxy = Login1ManagerProxy::new(&system).await?;
    let mut signals = proxy.receive_prepare_for_sleep().await?;
    while let Some(signal) = signals.next().await {
        let args = signal.args()?;
        if !*args.start() {
            tracing::info!("sistema retomou da suspensão; reaplicando o estado");
            engine.reapply().await;
        }
    }
    Ok(())
}
