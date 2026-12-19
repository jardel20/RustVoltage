//! Acesso somente-leitura a sysfs/procfs com raiz parametrizável.
//!
//! Todas as funções recebem caminhos ABSOLUTOS do sistema (`/sys/...`, `/proc/...`);
//! a raiz é aplicada internamente. Em produção a raiz é `/`; nos testes é um
//! diretório temporário com uma árvore falsa.
//!
//! Leituras que falham (arquivo ausente, sem permissão, conteúdo inválido) devolvem
//! `None` e não interrompem a coleta: em hardware diferente, atributos somem sem aviso.
use std::path::{Path, PathBuf};

/// Raiz do sistema de arquivos ("/" em produção, diretório temporário nos testes).
#[derive(Debug, Clone)]
pub struct SysfsRoot {
    root: PathBuf,
}

impl Default for SysfsRoot {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/"),
        }
    }
}

impl SysfsRoot {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Junta um caminho absoluto do sistema ("/sys/...") à raiz.
    pub fn path(&self, abs: impl AsRef<Path>) -> PathBuf {
        let abs = abs.as_ref();
        self.root.join(abs.strip_prefix("/").unwrap_or(abs))
    }

    /// Conteúdo do arquivo sem espaços nas bordas (quebras de linha inclusive).
    pub fn read_string(&self, abs: impl AsRef<Path>) -> Option<String> {
        let path = self.path(abs);
        match std::fs::read_to_string(&path) {
            Ok(s) => Some(s.trim().to_owned()),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::debug!(path = %path.display(), erro = %e, "leitura ignorada");
                }
                None
            }
        }
    }

    /// Lê um inteiro sem sinal; `None` se ausente ou inválido.
    pub fn read_u64(&self, abs: impl AsRef<Path>) -> Option<u64> {
        self.read_string(abs)?.parse().ok()
    }

    /// Lê um inteiro com sinal; `None` se ausente ou inválido.
    pub fn read_i64(&self, abs: impl AsRef<Path>) -> Option<i64> {
        self.read_string(abs)?.parse().ok()
    }

    /// Lê um número de ponto flutuante; `None` se ausente ou inválido.
    pub fn read_f32(&self, abs: impl AsRef<Path>) -> Option<f32> {
        self.read_string(abs)?.parse().ok()
    }

    /// Indica se o caminho existe (segue symlinks).
    pub fn exists(&self, abs: impl AsRef<Path>) -> bool {
        self.path(abs).exists()
    }

    /// Nomes das entradas de um diretório, em ordem alfabética.
    /// Diretório ausente → vazio.
    pub fn list_dir(&self, abs: impl AsRef<Path>) -> Vec<String> {
        let mut names: Vec<String> = match std::fs::read_dir(self.path(abs)) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => Vec::new(),
        };
        names.sort();
        names
    }

    /// Caminhos absolutos (do sistema) de subdiretórios cujo nome começa com `prefixo`
    /// ou termina com `sufixo`. Segue symlinks, então `/sys/class/*` funciona.
    pub fn dirs_matching(
        &self,
        parent_abs: impl AsRef<Path>,
        prefixo: &str,
        sufixo: &str,
    ) -> Vec<PathBuf> {
        let parent = parent_abs.as_ref();
        self.list_dir(parent)
            .into_iter()
            .filter(|n| n.starts_with(prefixo) && n.ends_with(sufixo))
            .filter(|n| self.path(parent.join(n)).is_dir())
            .map(|n| parent.join(n))
            .collect()
    }

    /// Localiza o dispositivo do driver `ideapad_acpi` (na máquina real: `VPC2004:00`).
    /// Devolve o caminho absoluto do sistema (ex.: `/sys/bus/platform/drivers/ideapad_acpi/VPC2004:00`).
    pub fn find_ideapad_device(&self) -> Option<PathBuf> {
        let base = Path::new("/sys/bus/platform/drivers/ideapad_acpi");
        // Entradas do driver: symlinks para o dispositivo (VPC2004:00) e arquivos
        // de controle (bind, unbind, module...). Só diretórios/symlinks para dirs.
        let dirs: Vec<PathBuf> = self
            .list_dir(base)
            .into_iter()
            .map(|n| base.join(n))
            .filter(|p| self.path(p).is_dir())
            .collect();
        // Prefere o dispositivo que de fato expõe os atributos de conservação/fn_lock.
        dirs.iter()
            .find(|p| self.exists(p.join("conservation_mode")) || self.exists(p.join("fn_lock")))
            .or_else(|| dirs.first())
            .cloned()
    }
}

/// Interpreta atributos do tipo "Fast Standard [Long_Life]" (`charge_types`, `usb_type`):
/// devolve todas as opções (sem colchetes) e a opção ativa (a marcada com colchetes).
pub fn parse_bracketed(texto: &str) -> (Vec<String>, Option<String>) {
    let mut opcoes = Vec::new();
    let mut ativa = None;
    for token in texto.split_whitespace() {
        if let Some(interno) = token.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
            ativa = Some(interno.to_owned());
            opcoes.push(interno.to_owned());
        } else {
            opcoes.push(token.to_owned());
        }
    }
    (opcoes, ativa)
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Monta árvores sysfs falsas em diretórios temporários.
    use super::SysfsRoot;
    use std::path::Path;

    /// Raiz temporária que é removida ao sair de escopo.
    pub struct Fake {
        #[allow(dead_code)]
        pub dir: tempfile::TempDir,
        pub root: SysfsRoot,
    }

    impl Fake {
        pub fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = SysfsRoot::new(dir.path());
            Self { dir, root }
        }

        /// Cria um arquivo com `conteudo` no caminho absoluto `abs` (criando pastas).
        pub fn file(&self, abs: &str, conteudo: &str) -> &Self {
            let p = self.root.path(Path::new(abs));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, conteudo).unwrap();
            self
        }

        pub fn dir(&self, abs: &str) -> &Self {
            std::fs::create_dir_all(self.root.path(Path::new(abs))).unwrap();
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::Fake;
    use super::*;

    #[test]
    fn leitura_com_trim_e_tipos() {
        let f = Fake::new();
        f.file("/sys/x/a", "  42\n")
            .file("/sys/x/b", "-7\n")
            .file("/sys/x/c", "3.5\n")
            .file("/sys/x/d", "lixo");
        assert_eq!(f.root.read_string("/sys/x/a").as_deref(), Some("42"));
        assert_eq!(f.root.read_u64("/sys/x/a"), Some(42));
        assert_eq!(f.root.read_i64("/sys/x/b"), Some(-7));
        assert_eq!(f.root.read_f32("/sys/x/c"), Some(3.5));
        assert_eq!(f.root.read_u64("/sys/x/d"), None);
        assert_eq!(f.root.read_string("/sys/x/inexistente"), None);
        assert!(f.root.exists("/sys/x/a"));
        assert!(!f.root.exists("/sys/x/nada"));
    }

    #[test]
    fn listagem_e_filtro() {
        let f = Fake::new();
        f.dir("/sys/class/leds/platform::kbd_backlight")
            .dir("/sys/class/leds/platform::micmute")
            .file("/sys/class/leds/arquivo", "x");
        assert_eq!(f.root.list_dir("/sys/class/leds").len(), 3);
        let kbd = f
            .root
            .dirs_matching("/sys/class/leds", "platform::", "kbd_backlight");
        assert_eq!(
            kbd,
            vec![PathBuf::from("/sys/class/leds/platform::kbd_backlight")]
        );
        assert!(f.root.list_dir("/sys/nao-existe").is_empty());
    }
}
