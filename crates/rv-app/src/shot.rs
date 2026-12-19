//! Modo de captura para verificação visual.
//!
//! Variáveis de ambiente (valem para o app real e para a demo):
//! - `RV_DEMO_SHOT=caminho.png`: salva um PNG da janela e encerra.
//! - `RV_DEMO_PAGE`: `home` | `battery` | `power` | `devices` | `history` | `rules` | `system` | `settings`.
//! - `RV_DEMO_THEME`: `system` | `light` | `dark` (só na sessão, não grava a configuração).
//! - `RV_DEMO_LANG`: `pt-BR` | `en` (só na sessão, não grava a configuração).
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use slint::ComponentHandle;

use crate::AppWindow;

/// Sobreposições de sessão lidas do ambiente. Nunca são gravadas na configuração.
#[derive(Debug, Clone, Default)]
pub struct Sobreposicoes {
    pub pagina: Option<String>,
    pub tema: Option<String>,
    pub idioma: Option<String>,
}

static SOBREPOSICOES: OnceLock<Sobreposicoes> = OnceLock::new();

/// Lê as variáveis uma vez, no início do processo.
pub fn iniciar() {
    let ler = |nome: &str| std::env::var(nome).ok().filter(|v| !v.trim().is_empty());
    let _ = SOBREPOSICOES.set(Sobreposicoes {
        pagina: ler("RV_DEMO_PAGE"),
        tema: ler("RV_DEMO_THEME"),
        idioma: ler("RV_DEMO_LANG"),
    });
}

pub fn sobreposicoes() -> Sobreposicoes {
    SOBREPOSICOES.get().cloned().unwrap_or_default()
}

/// Caminho do PNG pedido por `RV_DEMO_SHOT`, se houver.
pub fn caminho_captura() -> Option<PathBuf> {
    std::env::var_os("RV_DEMO_SHOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Captura só a janela (não a tela inteira) e grava em PNG.
pub fn capturar(ui: &AppWindow, caminho: &Path) -> Result<(), String> {
    let buf = ui
        .window()
        .take_snapshot()
        .map_err(|e| format!("falha no snapshot: {e}"))?;
    let rgba: Vec<u8> = buf
        .as_slice()
        .iter()
        .flat_map(|p| [p.r, p.g, p.b, p.a])
        .collect();
    salvar_png(caminho, buf.width(), buf.height(), &rgba)
        .map_err(|e| format!("falha ao salvar PNG: {e}"))
}

// ---------- PNG mínimo (sem dependências) ----------

fn crc32(dados: &[u8]) -> u32 {
    let mut c: u32 = 0xffff_ffff;
    for &b in dados {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

fn adler32(dados: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &d in dados {
        a = (a + d as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn bloco_png(saida: &mut Vec<u8>, tipo: &[u8; 4], dados: &[u8]) {
    saida.extend_from_slice(&(dados.len() as u32).to_be_bytes());
    let mut td = tipo.to_vec();
    td.extend_from_slice(dados);
    saida.extend_from_slice(&td);
    saida.extend_from_slice(&crc32(&td).to_be_bytes());
}

/// Grava RGBA de 8 bits em PNG (filtro 0, deflate sem compressão).
pub fn salvar_png(caminho: &Path, largura: u32, altura: u32, rgba: &[u8]) -> std::io::Result<()> {
    let linha = largura as usize * 4;
    let mut bruto = Vec::with_capacity((linha + 1) * altura as usize);
    for y in 0..altura as usize {
        bruto.push(0);
        bruto.extend_from_slice(&rgba[y * linha..(y + 1) * linha]);
    }
    let mut z = vec![0x78, 0x01];
    let blocos: Vec<&[u8]> = bruto.chunks(65535).collect();
    for (i, bloco) in blocos.iter().enumerate() {
        z.push(if i + 1 == blocos.len() { 1 } else { 0 });
        let len = bloco.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(bloco);
    }
    z.extend_from_slice(&adler32(&bruto).to_be_bytes());

    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&largura.to_be_bytes());
    ihdr.extend_from_slice(&altura.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut saida = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bloco_png(&mut saida, b"IHDR", &ihdr);
    bloco_png(&mut saida, b"IDAT", &z);
    bloco_png(&mut saida, b"IEND", &[]);
    std::fs::write(caminho, saida)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_tem_assinatura_e_tamanho_coerente() {
        let dir = std::env::temp_dir().join(format!("rv-shot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let caminho = dir.join("t.png");
        salvar_png(&caminho, 2, 2, &[255; 16]).unwrap();
        let bytes = std::fs::read(&caminho).unwrap();
        assert_eq!(
            &bytes[..8],
            &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        );
        assert!(bytes.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
