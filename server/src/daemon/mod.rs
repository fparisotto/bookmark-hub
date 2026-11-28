use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use tracing::{debug, error};

use crate::db::bookmark::AiGenerationStatus;
use crate::LlmParams;

pub mod add_bookmark;
pub mod embeddings;
pub mod text_ai;

pub const DAEMON_IDLE_SLEEP: Duration = Duration::from_secs(300);
pub const AI_GENERATION_MAX_RETRIES: i16 = 5;

#[derive(Debug, Clone)]
pub struct AiDaemonSettings {
    pub text_chunk_size: usize,
    pub text_chunk_overlap: usize,
    pub embed_chunk_size: usize,
    pub embed_chunk_overlap: usize,
    pub text_claim_window: ChronoDuration,
    pub embed_claim_window: ChronoDuration,
}

impl AiDaemonSettings {
    pub fn from_llm_params(params: &LlmParams) -> anyhow::Result<Self> {
        params.validate_runtime_settings()?;
        Ok(Self {
            text_chunk_size: params.resolved_text_chunk_size(),
            text_chunk_overlap: params.resolved_text_chunk_overlap(),
            embed_chunk_size: params.ai_embed_chunk_size,
            embed_chunk_overlap: params.ai_embed_chunk_overlap,
            text_claim_window: ChronoDuration::seconds(params.ai_text_claim_window_secs as i64),
            embed_claim_window: ChronoDuration::seconds(params.ai_embed_claim_window_secs as i64),
        })
    }
}

/// Run `step` until it reports no more work or fails, then wait for a wake-up
/// signal or for the idle period.
pub(crate) async fn run_loop<F, Fut>(
    name: &str,
    mut wake: tokio::sync::watch::Receiver<()>,
    mut step: F,
) -> anyhow::Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<bool>>,
{
    let mut interval = tokio::time::interval(DAEMON_IDLE_SLEEP);
    loop {
        loop {
            match step().await {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => {
                    error!(daemon = name, ?error, "Daemon step failed");
                    break;
                }
            }
        }

        tokio::select! {
            _ = wake.changed() => {
                debug!(daemon = name, "Notification received, checking for tasks");
                interval.reset();
            }
            _ = interval.tick() => {
                debug!(daemon = name, "{DAEMON_IDLE_SLEEP:?} passed, checking for tasks");
            }
        }
    }
}

/// State to store after an AI task fails: the status, the attempt count and
/// the time of the next attempt.
pub(crate) fn ai_failure_state(previous_attempts: i16) -> (AiGenerationStatus, i16, DateTime<Utc>) {
    let attempts = previous_attempts + 1;
    if attempts >= AI_GENERATION_MAX_RETRIES {
        (AiGenerationStatus::Fail, attempts, Utc::now())
    } else {
        (
            AiGenerationStatus::Pending,
            attempts,
            Utc::now() + ai_generation_backoff(attempts),
        )
    }
}

pub fn ai_generation_backoff(attempt: i16) -> ChronoDuration {
    match attempt {
        1 => ChronoDuration::minutes(5),
        2 => ChronoDuration::minutes(15),
        3 => ChronoDuration::hours(1),
        4 => ChronoDuration::hours(6),
        _ => ChronoDuration::hours(24),
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration as ChronoDuration;

    use super::ai_generation_backoff;

    #[test]
    fn ai_generation_backoff_uses_step_schedule() {
        assert_eq!(ai_generation_backoff(1), ChronoDuration::minutes(5));
        assert_eq!(ai_generation_backoff(2), ChronoDuration::minutes(15));
        assert_eq!(ai_generation_backoff(3), ChronoDuration::hours(1));
        assert_eq!(ai_generation_backoff(4), ChronoDuration::hours(6));
        assert_eq!(ai_generation_backoff(5), ChronoDuration::hours(24));
        assert_eq!(ai_generation_backoff(8), ChronoDuration::hours(24));
    }
}
