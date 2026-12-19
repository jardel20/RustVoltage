// Compila a UI Slint e embute as traduções pt_BR de `ui/translations`.
use slint_build::{CompilerConfiguration, DefaultTranslationContext};

fn main() {
    // Sem contexto padrão: os textos `@tr` do .po não levam msgctxt com o nome do componente.
    let config = CompilerConfiguration::new()
        .with_bundled_translations("../../ui/translations")
        .with_default_translation_context(DefaultTranslationContext::None);
    slint_build::compile_with_config("../../ui/app-window.slint", config)
        .expect("falha ao compilar a UI Slint");
}
