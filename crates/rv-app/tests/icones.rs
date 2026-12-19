//! Confere se todo `@image-url("...")` de `ui/**/*.slint` aponta para um arquivo que existe.
//!
//! O caminho é resolvido a partir da pasta do `.slint` que o usa, como o compilador do Slint faz.
//! Um ícone faltando vira um `Image` vazio na tela, então o teste lista cada referência quebrada.
use std::fs;
use std::path::{Path, PathBuf};

const UI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui");
const MARCA: &str = "@image-url(";

fn coleta_slint(dir: &Path, saida: &mut Vec<PathBuf>) {
    let Ok(entradas) = fs::read_dir(dir) else {
        return;
    };
    let mut caminhos: Vec<PathBuf> = entradas.flatten().map(|e| e.path()).collect();
    caminhos.sort();
    for caminho in caminhos {
        if caminho.is_dir() {
            coleta_slint(&caminho, saida);
        } else if caminho.extension().is_some_and(|e| e == "slint") {
            saida.push(caminho);
        }
    }
}

/// Caminhos literais passados a `@image-url("...")` em um texto `.slint`.
fn caminhos_de_imagem(texto: &str) -> Vec<String> {
    texto
        .match_indices(MARCA)
        .filter_map(|(pos, _)| {
            let resto = &texto[pos + MARCA.len()..];
            let inicio = resto.find('"')? + 1;
            let fim = resto[inicio..].find('"')?;
            Some(resto[inicio..inicio + fim].to_owned())
        })
        .collect()
}

#[test]
fn todo_image_url_aponta_para_arquivo_existente() {
    let mut arquivos = Vec::new();
    coleta_slint(Path::new(UI_DIR), &mut arquivos);
    assert!(!arquivos.is_empty(), "nenhum .slint em ui/");

    let mut total = 0;
    let mut quebradas = Vec::new();
    for arquivo in &arquivos {
        let texto = fs::read_to_string(arquivo).expect("ler .slint");
        let pasta = arquivo.parent().expect("pasta do .slint");
        for caminho in caminhos_de_imagem(&texto) {
            total += 1;
            if !pasta.join(&caminho).is_file() {
                quebradas.push(format!("{}: {caminho}", arquivo.display()));
            }
        }
    }
    assert!(
        total > 0,
        "nenhum @image-url encontrado: caminho de ui/ errado?"
    );
    assert!(
        quebradas.is_empty(),
        "ícones faltando ({}):\n{}",
        quebradas.len(),
        quebradas.join("\n")
    );
}

#[test]
fn extrai_caminhos_do_image_url() {
    let fonte = r#"
        icon: @image-url("../icons/phosphor/plug.svg");
        icon: flag ? @image-url("a.svg") : @image-url("b.svg");
    "#;
    assert_eq!(
        caminhos_de_imagem(fonte),
        vec!["../icons/phosphor/plug.svg", "a.svg", "b.svg"]
    );
}
