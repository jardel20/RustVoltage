//! Notificações do sistema (`org.freedesktop.Notifications`, via notify-rust).
//!
//! O envio é bloqueante no D-Bus, então vai para uma thread de bloqueio. Falhas viram log.

/// Envia uma notificação do RustVoltage. Não espera o servidor responder.
pub fn enviar(titulo: String, corpo: String) {
    tokio::task::spawn_blocking(move || {
        let resultado = notify_rust::Notification::new()
            .appname("RustVoltage")
            .summary(&titulo)
            .body(&corpo)
            .icon("rustvoltage")
            .show();
        if let Err(e) = resultado {
            tracing::warn!(erro = %e, "não consegui enviar a notificação");
        }
    });
}
