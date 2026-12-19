//! Teste de RAM em espaço de usuário. Roda no helper (root), com `mlock` quando possível.
//!
//! Não substitui o memtest86+: o teste roda dentro do sistema operacional, que ocupa parte
//! da memória, e não cobre as regiões que o kernel não entrega ao processo.
//!
//! Padrões: zeros, uns, bits isolados (walking ones), endereço próprio e aleatório com
//! semente. Cada padrão é gravado por inteiro e lido de volta; qualquer diferença conta
//! como erro. Os valores são calculados por índice (sem estado), então a leitura compara
//! com o mesmo valor esperado.

use std::sync::atomic::{AtomicBool, Ordering};

/// Padrões de teste, na ordem em que rodam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Padrao {
    Zeros,
    Uns,
    BitIsolado,
    Endereco,
    Aleatorio,
}

impl Padrao {
    pub const TODOS: [Padrao; 5] = [
        Padrao::Zeros,
        Padrao::Uns,
        Padrao::BitIsolado,
        Padrao::Endereco,
        Padrao::Aleatorio,
    ];

    pub const fn nome(self) -> &'static str {
        match self {
            Padrao::Zeros => "zeros",
            Padrao::Uns => "uns",
            Padrao::BitIsolado => "bits isolados",
            Padrao::Endereco => "endereço próprio",
            Padrao::Aleatorio => "aleatório",
        }
    }

    /// Valor esperado na posição `i` da região, para a semente `semente`.
    pub fn valor(self, i: usize, semente: u64) -> u64 {
        match self {
            Padrao::Zeros => 0,
            Padrao::Uns => u64::MAX,
            Padrao::BitIsolado => 1u64 << (i % 64),
            Padrao::Endereco => (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ semente,
            Padrao::Aleatorio => splitmix64(semente.wrapping_add(i as u64)),
        }
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Resultado de um padrão.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultadoPadrao {
    pub padrao: Padrao,
    /// Palavras de 64 bits lidas com valor diferente do esperado.
    pub erros: u64,
}

/// Resultado do teste inteiro.
#[derive(Debug, Clone, PartialEq)]
pub struct Relatorio {
    pub mib: u64,
    /// `true` se a região ficou travada na RAM (`mlock` funcionou).
    pub travada: bool,
    pub padroes: Vec<ResultadoPadrao>,
    pub segundos: f64,
}

impl Relatorio {
    pub fn erros_totais(&self) -> u64 {
        self.padroes.iter().map(|p| p.erros).sum()
    }
}

/// Executa o teste sobre `mib` MiB. `progresso(percent, mensagem)` é chamado com frequência.
/// Devolve `None` se `cancelar` for ligado durante a execução.
pub fn run(
    mib: u64,
    semente: u64,
    progresso: &mut dyn FnMut(u8, &str),
    cancelar: &AtomicBool,
) -> Option<Relatorio> {
    let palavras = (mib * 1024 * 1024 / 8) as usize;
    let mut regiao = vec![0u64; palavras];
    let travada = mlock(&regiao);
    let inicio = std::time::Instant::now();
    let total_passos = (Padrao::TODOS.len() * 2) as u64;
    let mut passo = 0u64;
    let mut padroes = Vec::new();
    const BLOCO: usize = 131_072; // 1 MiB de palavras de 64 bits

    for padrao in Padrao::TODOS {
        let mut erros = 0u64;
        // Escrita
        for (b, bloco) in regiao.chunks_mut(BLOCO).enumerate() {
            if cancelar.load(Ordering::Relaxed) {
                munlock(&regiao, travada);
                return None;
            }
            let base = b * BLOCO;
            for (k, w) in bloco.iter_mut().enumerate() {
                *w = padrao.valor(base + k, semente);
            }
        }
        passo += 1;
        progresso(
            percent(passo, total_passos),
            &format!("Gravando: {}", padrao.nome()),
        );
        // Leitura e comparação
        for (b, bloco) in regiao.chunks(BLOCO).enumerate() {
            if cancelar.load(Ordering::Relaxed) {
                munlock(&regiao, travada);
                return None;
            }
            let base = b * BLOCO;
            for (k, w) in bloco.iter().enumerate() {
                if *w != padrao.valor(base + k, semente) {
                    erros += 1;
                }
            }
        }
        passo += 1;
        progresso(
            percent(passo, total_passos),
            &format!("Lendo: {}", padrao.nome()),
        );
        padroes.push(ResultadoPadrao { padrao, erros });
    }
    munlock(&regiao, travada);
    Some(Relatorio {
        mib,
        travada,
        padroes,
        segundos: inicio.elapsed().as_secs_f64(),
    })
}

fn percent(feito: u64, total: u64) -> u8 {
    ((feito * 100) / total.max(1)).min(100) as u8
}

fn mlock(regiao: &[u64]) -> bool {
    if regiao.is_empty() {
        return false;
    }
    // SAFETY: a região é uma fatia viva de `regiao`; `mlock` só altera a residência da página.
    unsafe {
        libc::mlock(
            regiao.as_ptr().cast::<libc::c_void>(),
            std::mem::size_of_val(regiao),
        ) == 0
    }
}

fn munlock(regiao: &[u64], travada: bool) {
    if travada && !regiao.is_empty() {
        // SAFETY: mesma região passada a `mlock`.
        unsafe {
            libc::munlock(
                regiao.as_ptr().cast::<libc::c_void>(),
                std::mem::size_of_val(regiao),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valores_dos_padroes() {
        assert_eq!(Padrao::Zeros.valor(5, 1), 0);
        assert_eq!(Padrao::Uns.valor(5, 1), u64::MAX);
        assert_eq!(Padrao::BitIsolado.valor(65, 1), 2);
        assert_eq!(
            Padrao::Aleatorio.valor(7, 9),
            Padrao::Aleatorio.valor(7, 9),
            "mesma semente e posição geram o mesmo valor"
        );
        assert_ne!(
            Padrao::Aleatorio.valor(7, 9),
            Padrao::Aleatorio.valor(7, 10)
        );
    }

    #[test]
    fn teste_pequeno_sem_erros() {
        let cancelar = AtomicBool::new(false);
        let mut ultimo = 0u8;
        let r = run(2, 1234, &mut |p, _| ultimo = p, &cancelar).expect("não cancelado");
        assert_eq!(r.mib, 2);
        assert_eq!(r.padroes.len(), Padrao::TODOS.len());
        assert_eq!(r.erros_totais(), 0);
        assert_eq!(ultimo, 100);
    }

    #[test]
    fn cancelamento_devolve_none() {
        let cancelar = AtomicBool::new(true);
        assert!(run(1, 1, &mut |_, _| {}, &cancelar).is_none());
    }
}
