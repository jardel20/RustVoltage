//! Monitoramento do modo viagem: uma verificação a cada 60 s.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::MissedTickBehavior;

use crate::engine::{Engine, now_unix};

/// Intervalo entre verificações do fim do modo viagem.
pub const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Regra de término, pura para poder ser testada sem esperar o relógio.
/// Termina quando a bateria encheu ou quando o prazo venceu (`u64::MAX` nunca vence).
pub fn should_finish(battery_full: bool, now: u64, until: u64) -> bool {
    battery_full || (until != u64::MAX && now >= until)
}

/// Laço da tarefa. Para quando o modo viagem termina.
pub async fn run(engine: Arc<Engine>) {
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        // A primeira espera completa na hora, então o estado é checado logo no início.
        ticker.tick().await;
        if engine.travel_tick(now_unix()).await {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::should_finish;

    #[test]
    fn termina_com_bateria_cheia_ou_prazo() {
        assert!(should_finish(true, 0, u64::MAX));
        assert!(should_finish(false, 100, 100));
        assert!(!should_finish(false, 99, 100));
        assert!(!should_finish(false, u64::MAX - 1, u64::MAX));
    }
}
