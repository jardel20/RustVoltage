//! Confere se todo `@tr("...")` dos arquivos `.slint` tem tradução no catálogo
//! `ui/translations/pt_BR/LC_MESSAGES/rv-app.po`.
//!
//! O teste lê os fontes do disco (sem compilar a UI), então roda com `cargo test`.
//! Formas de `@tr` do Slint tratadas:
//! - `@tr("texto", args...)`: chave `(sem contexto, "texto")`; os argumentos não entram na chave.
//! - `@tr("contexto" => "texto")`: chave `(Some("contexto"), "texto")` (msgctxt).
//! - `@tr("singular" | "plural" % n)`: chave `(sem contexto, "singular")` com `msgid_plural`
//!   igual a "plural" e duas formas de `msgstr` não vazias (nplurals=2 no cabeçalho).
//!
//! Se um `@tr` novo entrar sem tradução, o teste falha e lista a chave que falta.
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const PO_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../ui/translations/pt_BR/LC_MESSAGES/rv-app.po"
);
const UI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui");

/// Chave de um texto traduzível: (msgctxt, msgid).
type Chave = (Option<String>, String);

/// Uma entrada do catálogo.
#[derive(Debug)]
struct Entrada {
    msgid_plural: Option<String>,
    msgstr: Vec<String>,
}

/// Um `@tr` encontrado num arquivo `.slint`.
#[derive(Debug)]
struct Uso {
    arquivo: PathBuf,
    linha: usize,
    chave: Chave,
    plural: Option<String>,
}

/// Lê um literal de string do Slint que começa em `s[0] == '"'`.
/// Devolve o texto decodificado e quantos bytes foram consumidos (aspas inclusas).
fn literal_slint(s: &str) -> Option<(String, usize)> {
    let mut indices = s.char_indices();
    if indices.next()?.1 != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escape = false;
    for (i, c) in indices {
        if escape {
            out.push(match c {
                'n' => '\n',
                't' => '\t',
                outro => outro,
            });
            escape = false;
        } else if c == '\\' {
            escape = true;
        } else if c == '"' {
            return Some((out, i + 1));
        } else {
            out.push(c);
        }
    }
    None
}

/// Lê todos os `@tr(` de um arquivo `.slint`.
fn usos_em(arquivo: &Path, texto: &str) -> Result<Vec<Uso>, String> {
    let mut usos = Vec::new();
    let mut inicio = 0;
    while let Some(pos) = texto[inicio..].find("@tr(") {
        let abs = inicio + pos + "@tr(".len();
        let linha = texto[..abs].matches('\n').count() + 1;
        let erro = |motivo: &str| format!("{}:{linha}: {motivo}", arquivo.display());

        let resto = texto[abs..].trim_start();
        let (primeiro, consumido) =
            literal_slint(resto).ok_or_else(|| erro("@tr sem literal de texto"))?;
        let depois = resto[consumido..].trim_start();

        let (chave, plural) = if let Some(r) = depois.strip_prefix("=>") {
            // Forma com contexto: `@tr("contexto" => "texto")`.
            let r = r.trim_start();
            let (texto_msg, _) =
                literal_slint(r).ok_or_else(|| erro("@tr com contexto sem texto"))?;
            ((Some(primeiro), texto_msg), None)
        } else if let Some(r) = depois.strip_prefix('|') {
            // Forma de plural: `@tr("singular" | "plural" % n)`.
            let r = r.trim_start();
            let (plural_txt, _) =
                literal_slint(r).ok_or_else(|| erro("@tr plural sem a forma plural"))?;
            ((None, primeiro), Some(plural_txt))
        } else {
            ((None, primeiro), None)
        };

        usos.push(Uso {
            arquivo: arquivo.to_path_buf(),
            linha,
            chave,
            plural,
        });
        inicio = abs;
    }
    Ok(usos)
}

/// Coleta todos os `.slint` sob `dir`, em ordem.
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

/// Decodifica um texto do `.po` (escapes `\"`, `\\`, `\n`, `\t`).
fn desescapa_po(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(outro) => out.push(outro),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Lê o catálogo: blocos separados por linha em branco. O cabeçalho (msgid vazio) é ignorado.
fn le_catalogo(texto: &str) -> HashMap<Chave, Entrada> {
    let mut mapa = HashMap::new();
    for bloco in texto.split("\n\n") {
        let mut msgctxt: Option<String> = None;
        let mut msgid: Option<String> = None;
        let mut msgid_plural: Option<String> = None;
        let mut msgstr: Vec<String> = Vec::new();
        // Campo da última linha, para as linhas de continuação (`"..."` sozinhas).
        let mut campo = "";
        for linha in bloco.lines().map(str::trim) {
            if linha.is_empty() || linha.starts_with('#') {
                continue;
            }
            let (nome, valor) = if let Some(v) = linha.strip_prefix("msgctxt ") {
                ("msgctxt", v)
            } else if let Some(v) = linha.strip_prefix("msgid_plural ") {
                ("msgid_plural", v)
            } else if let Some(v) = linha.strip_prefix("msgid ") {
                ("msgid", v)
            } else if linha.starts_with("msgstr[") {
                let v = linha.split_once(' ').map_or("", |(_, v)| v);
                ("msgstr", v)
            } else if let Some(v) = linha.strip_prefix("msgstr ") {
                ("msgstr", v)
            } else {
                ("", linha)
            };
            let pedaco = valor
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .map(desescapa_po)
                .unwrap_or_default();
            match nome {
                "msgctxt" => {
                    msgctxt = Some(pedaco);
                    campo = "msgctxt";
                }
                "msgid" => {
                    msgid = Some(pedaco);
                    campo = "msgid";
                }
                "msgid_plural" => {
                    msgid_plural = Some(pedaco);
                    campo = "msgid_plural";
                }
                "msgstr" => {
                    msgstr.push(pedaco);
                    campo = "msgstr";
                }
                _ => match campo {
                    "msgctxt" => msgctxt.get_or_insert_with(String::new).push_str(&pedaco),
                    "msgid" => msgid.get_or_insert_with(String::new).push_str(&pedaco),
                    "msgid_plural" => msgid_plural
                        .get_or_insert_with(String::new)
                        .push_str(&pedaco),
                    "msgstr" => {
                        if let Some(ultimo) = msgstr.last_mut() {
                            ultimo.push_str(&pedaco);
                        }
                    }
                    _ => {}
                },
            }
        }
        let Some(id) = msgid.filter(|m| !m.is_empty()) else {
            continue;
        };
        mapa.insert(
            (msgctxt, id),
            Entrada {
                msgid_plural,
                msgstr,
            },
        );
    }
    mapa
}

/// Todos os `@tr` de `ui/`, ou o erro de sintaxe que o teste não soube ler.
fn todos_os_usos() -> Result<Vec<Uso>, String> {
    let mut arquivos = Vec::new();
    coleta_slint(Path::new(UI_DIR), &mut arquivos);
    let mut usos = Vec::new();
    for arquivo in arquivos {
        let texto =
            fs::read_to_string(&arquivo).map_err(|e| format!("{}: {e}", arquivo.display()))?;
        usos.extend(usos_em(&arquivo, &texto)?);
    }
    Ok(usos)
}

#[test]
fn literal_slint_decodifica_escapes() {
    let (texto, consumido) = literal_slint(r#""Wi-Fi é \"{}\"", resto"#).unwrap();
    assert_eq!(texto, "Wi-Fi é \"{}\"");
    // Consome só o literal, incluindo as aspas de abertura e fechamento.
    assert_eq!(
        &r#""Wi-Fi é \"{}\"", resto"#[..consumido],
        "\"Wi-Fi é \\\"{}\\\"\""
    );
}

#[test]
fn usos_reconhece_as_formas_do_slint() {
    let fonte = r#"
        a: @tr("Texto simples");
        b: @tr("Com {} args", x);
        c: @tr("ctx" => "Com contexto");
        d: @tr("um item" | "{} itens" % n);
    "#;
    let usos = usos_em(Path::new("teste.slint"), fonte).unwrap();
    let chaves: Vec<&Chave> = usos.iter().map(|u| &u.chave).collect();
    assert_eq!(chaves[0], &(None, "Texto simples".to_owned()));
    assert_eq!(chaves[1], &(None, "Com {} args".to_owned()));
    assert_eq!(
        chaves[2],
        &(Some("ctx".to_owned()), "Com contexto".to_owned())
    );
    assert_eq!(chaves[3], &(None, "um item".to_owned()));
    assert_eq!(usos[3].plural.as_deref(), Some("{} itens"));
    assert_eq!(usos[0].linha, 2);
}

#[test]
fn todo_tr_de_ui_tem_traducao_pt_br() {
    let usos = todos_os_usos().expect("@tr mal formado em ui/");
    assert!(
        usos.len() > 100,
        "poucos @tr encontrados ({}): caminho de ui/ errado?",
        usos.len()
    );

    let po = fs::read_to_string(PO_PATH).expect("não consegui ler o rv-app.po");
    let catalogo = le_catalogo(&po);

    let mut problemas = Vec::new();
    for uso in &usos {
        let Some(entrada) = catalogo.get(&uso.chave) else {
            problemas.push(format!(
                "{}:{}: falta msgid {:?} (contexto {:?})",
                uso.arquivo.display(),
                uso.linha,
                uso.chave.1,
                uso.chave.0
            ));
            continue;
        };
        if entrada.msgstr.first().is_none_or(|s| s.is_empty()) {
            problemas.push(format!(
                "{}:{}: msgstr vazia para {:?}",
                uso.arquivo.display(),
                uso.linha,
                uso.chave.1
            ));
        }
        if let Some(plural) = &uso.plural {
            let ok_plural = entrada.msgid_plural.as_deref() == Some(plural.as_str());
            let formas_ok =
                entrada.msgstr.len() == 2 && entrada.msgstr.iter().all(|s| !s.is_empty());
            if !ok_plural || !formas_ok {
                problemas.push(format!(
                    "{}:{}: plural {:?} sem msgid_plural/duas formas em pt_BR",
                    uso.arquivo.display(),
                    uso.linha,
                    plural
                ));
            }
        }
    }
    assert!(
        problemas.is_empty(),
        "traduções faltando ou vazias ({}):\n{}",
        problemas.len(),
        problemas.join("\n")
    );
}
