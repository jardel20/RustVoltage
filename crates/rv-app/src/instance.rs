//! Instância única: o nome `org.rustvoltage.App` no barramento de SESSÃO.
//!
//! A primeira instância registra o nome e serve `Activate`. Uma segunda execução recebe
//! `NameTaken`, chama `Activate` na primeira (que mostra a janela) e sai.
use tokio::sync::mpsc::UnboundedSender;

pub const NOME: &str = "org.rustvoltage.App";
pub const CAMINHO: &str = "/org/rustvoltage/App";
pub const INTERFACE: &str = "org.rustvoltage.App1";

/// Objeto exportado pela primeira instância.
pub struct Ativacao {
    tx: UnboundedSender<()>,
}

#[zbus::interface(name = "org.rustvoltage.App1")]
impl Ativacao {
    /// Chamado por uma segunda execução: pede para mostrar a janela.
    fn activate(&self) {
        let _ = self.tx.send(());
    }
}

/// Resultado de [`adquirir`].
pub enum Instancia {
    /// Esta é a principal. Mantenha o valor vivo enquanto o app roda.
    Principal(Guarda),
    /// Outra instância já está rodando e foi ativada.
    JaExiste,
    /// Sem barramento de sessão: segue sem instância única.
    SemBarramento,
}

pub struct Guarda {
    _conexao: zbus::Connection,
}

/// Tenta virar a instância principal. Em `JaExiste`, pede à principal para mostrar a janela.
pub async fn adquirir(tx: UnboundedSender<()>) -> Instancia {
    // O zbus pede por padrão ALLOW_REPLACEMENT e REPLACE_EXISTING, o que deixaria esta
    // execução tomar o nome da principal. Desligamos ambas: com só DO_NOT_QUEUE, uma
    // segunda execução recebe `NameTaken` e ativa a principal.
    let registrar = zbus::connection::Builder::session()
        .name(NOME)
        .allow_name_replacements(false)
        .replace_existing_names(false)
        .serve_at(CAMINHO, Ativacao { tx })
        .build();
    match registrar.await {
        Ok(conexao) => Instancia::Principal(Guarda { _conexao: conexao }),
        Err(zbus::Error::NameTaken) => {
            if let Err(e) = ativar_existente().await {
                tracing::warn!(erro = %e, "não consegui ativar a instância existente");
            }
            Instancia::JaExiste
        }
        Err(e) => {
            tracing::warn!(erro = %e, "barramento de sessão indisponível; instância única desativada");
            Instancia::SemBarramento
        }
    }
}

async fn ativar_existente() -> zbus::Result<()> {
    let sessao = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(&sessao, NOME, CAMINHO, INTERFACE).await?;
    proxy.call_noreply("Activate", &()).await
}
