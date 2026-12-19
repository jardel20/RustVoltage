//! Cliente do helper privilegiado (reexporta o contrato de `rv-dbus`).
pub use rv_dbus::{BUS_NAME, HelperProxy, OBJECT_PATH, SettingKey};

use crate::Result;

/// Mensagem exibida quando o helper não está ativo (serviço systemd não instalado).
pub const MSG_HELPER_AUSENTE: &str = "O helper do RustVoltage não está ativo. Ative services.rustvoltage.enable no NixOS e reconstrua o sistema.";

/// Conecta ao barramento de sistema e prepara o proxy do helper. O helper é ativado sob
/// demanda pelo D-Bus, então a ausência só aparece na primeira chamada (ver [`friendly_error`]).
pub async fn connect() -> Result<HelperProxy<'static>> {
    let conn = zbus::Connection::system().await?;
    let proxy = HelperProxy::new(&conn).await?;
    Ok(proxy)
}

/// Mensagem para um erro devolvido pelo D-Bus: nome (ex.: `...Helper1.Error.NotAuthorized`)
/// e texto de detalhe. Separada de [`friendly_error`] para ser testável sem `zbus::Error`.
pub fn mensagem_de_erro_remoto(nome: &str, detalhe: &str) -> String {
    const PREFIXO: &str = "org.rustvoltage.Helper1.Error.";
    let detalhe = detalhe.trim();
    match nome {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner" => MSG_HELPER_AUSENTE.to_owned(),
        "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.DBus.Error.AuthFailed" => {
            "Autenticação cancelada ou negada".to_owned()
        }
        n if n == format!("{PREFIXO}NotAuthorized") => {
            "Autenticação cancelada ou negada".to_owned()
        }
        n if n == format!("{PREFIXO}InvalidValue") => {
            format!("Valor recusado pelo helper: {detalhe}")
        }
        n if n == format!("{PREFIXO}Unsupported") => {
            format!("Recurso não suportado nesta máquina: {detalhe}")
        }
        n if n == format!("{PREFIXO}Io") => format!("Falha ao gravar no sistema: {detalhe}"),
        outro => format!("Erro do helper ({outro}): {detalhe}"),
    }
}

/// Traduz um erro D-Bus em mensagem para o usuário (pt-BR).
pub fn friendly_error(err: &zbus::Error) -> String {
    match err {
        zbus::Error::MethodError(nome, detalhe, _) => {
            mensagem_de_erro_remoto(nome.as_str(), detalhe.as_deref().unwrap_or(""))
        }
        zbus::Error::FDO(fdo) => match fdo.as_ref() {
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_) => {
                MSG_HELPER_AUSENTE.to_owned()
            }
            zbus::fdo::Error::AccessDenied(_) | zbus::fdo::Error::AuthFailed(_) => {
                "Autenticação cancelada ou negada".to_owned()
            }
            outro => format!("Falha de comunicação com o helper: {outro}"),
        },
        outro => format!("Falha de comunicação com o helper: {outro}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erros_remotos_do_helper() {
        assert_eq!(
            mensagem_de_erro_remoto("org.rustvoltage.Helper1.Error.NotAuthorized", "x"),
            "Autenticação cancelada ou negada"
        );
        assert_eq!(
            mensagem_de_erro_remoto("org.rustvoltage.Helper1.Error.InvalidValue", " 7 "),
            "Valor recusado pelo helper: 7"
        );
        assert_eq!(
            mensagem_de_erro_remoto("org.freedesktop.DBus.Error.ServiceUnknown", ""),
            MSG_HELPER_AUSENTE
        );
    }

    #[test]
    fn helper_ausente_e_autenticacao() {
        let ausente = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown("x".into())));
        assert_eq!(friendly_error(&ausente), MSG_HELPER_AUSENTE);
        assert!(MSG_HELPER_AUSENTE.contains("services.rustvoltage.enable"));
        let negado = zbus::Error::FDO(Box::new(zbus::fdo::Error::AccessDenied("x".into())));
        assert_eq!(friendly_error(&negado), "Autenticação cancelada ou negada");
    }
}
