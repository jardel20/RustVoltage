//! Autorização de escritas.
//!
//! Em produção, [`PolkitAuthorizer`] chama `CheckAuthorization` do polkit no barramento
//! do sistema. Os autorizadores fixos ([`Fixed`]) existem só para testes.

use std::collections::HashMap;

use futures_util::future::BoxFuture;
use zbus::Variant;

/// Flag polkit `AllowUserInteraction`: permite pedir senha ao usuário.
const FLAG_ALLOW_USER_INTERACTION: u32 = 1;

/// Decide se o remetente pode executar a ação polkit.
pub trait Authorizer: Send + Sync {
    /// `sender` é `None` quando a mensagem não veio de um barramento (p2p). Nesse caso
    /// a decisão deve ser negar.
    fn authorize<'a>(
        &'a self,
        sender: Option<&'a str>,
        action: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>>;
}

/// Proxy mínimo de `org.freedesktop.PolicyKit1.Authority`.
#[zbus::proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
trait Authority {
    fn check_authorization(
        &self,
        subject: (&str, HashMap<&str, Variant<'_>>),
        action_id: &str,
        details: HashMap<&str, &str>,
        flags: u32,
        cancellation_id: &str,
    ) -> zbus::Result<(bool, bool, HashMap<String, String>)>;
}

/// Autorizador real: pergunta ao polkit sobre o remetente do barramento.
pub struct PolkitAuthorizer {
    proxy: AuthorityProxy<'static>,
}

impl PolkitAuthorizer {
    /// `system` deve ser uma conexão ao barramento do sistema, com `method_timeout`
    /// generoso, porque o polkit pode esperar a senha do usuário.
    pub async fn new(system: zbus::Connection) -> zbus::Result<Self> {
        Ok(Self {
            proxy: AuthorityProxy::new(&system).await?,
        })
    }
}

impl Authorizer for PolkitAuthorizer {
    fn authorize<'a>(
        &'a self,
        sender: Option<&'a str>,
        action: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            let Some(sender) = sender else {
                return Ok(false);
            };
            let subject = (
                "system-bus-name",
                HashMap::from([("name", Variant::from(sender))]),
            );
            let (authorized, _challenge, _details) = self
                .proxy
                .check_authorization(
                    subject,
                    action,
                    HashMap::new(),
                    FLAG_ALLOW_USER_INTERACTION,
                    "",
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(authorized)
        })
    }
}

/// Autorizador fixo, para testes: sempre concede ou sempre nega.
#[derive(Debug, Clone, Copy)]
pub struct Fixed(pub bool);

impl Authorizer for Fixed {
    fn authorize<'a>(
        &'a self,
        _sender: Option<&'a str>,
        _action: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        let answer = self.0;
        Box::pin(async move { Ok(answer) })
    }
}
