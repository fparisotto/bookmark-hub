use anyhow::{Context, Result};
use chrono::Utc;
use tracing::{debug, error, info};

use super::{ai_failure_state, AiDaemonSettings};
use crate::db::ai::{self, EmbeddingGenerationCandidate};
use crate::db::chunks::store_chunks_with_embeddings;
use crate::db::PgPool;
use crate::llm::{self, LlmClient};
use crate::{tokenizer, EMBEDDING_PIPELINE_VERSION};

const QUERY_LIMIT: usize = 5;

pub async fn run(
    pool: &PgPool,
    new_bookmark_rx: tokio::sync::watch::Receiver<()>,
    client: &LlmClient,
    settings: &AiDaemonSettings,
) -> Result<()> {
    info!(
        model = %client.embedding_model,
        ndims = %client.embedding_ndims,
        "Starting embeddings daemon"
    );

    super::run_loop("embeddings", new_bookmark_rx, || {
        execute_step(pool, client, settings)
    })
    .await
}

async fn execute_step(
    pool: &PgPool,
    client: &LlmClient,
    settings: &AiDaemonSettings,
) -> Result<bool> {
    let bookmarks: Vec<EmbeddingGenerationCandidate> = ai::claim_bookmarks_pending_embeddings(
        pool,
        QUERY_LIMIT,
        Utc::now(),
        settings.embed_claim_window,
    )
    .await?;

    if bookmarks.is_empty() {
        debug!("No bookmarks pending embeddings");
        return Ok(false);
    }

    info!(bookmark_count = bookmarks.len(), "Claimed embedding tasks");

    for candidate in bookmarks {
        match process_bookmark_chunks(&candidate, pool, client, settings).await {
            Ok(chunk_count) => {
                info!(
                    bookmark_id = %candidate.bookmark_id,
                    user_id = %candidate.user_id,
                    chunk_count,
                    "Successfully processed embeddings"
                );
            }
            Err(error) => {
                let (status, attempts, next_attempt_at) = ai_failure_state(candidate.attempts);
                ai::mark_embedding_failure(
                    pool,
                    candidate.user_id,
                    &candidate.bookmark_id,
                    status,
                    attempts,
                    next_attempt_at,
                    &format!("{error:#}"),
                )
                .await?;
                error!(
                    bookmark_id = %candidate.bookmark_id,
                    ?error,
                    ?status,
                    attempts,
                    next_attempt_at = %next_attempt_at,
                    "Embedding task failed"
                );
            }
        }
    }

    Ok(true)
}

async fn process_bookmark_chunks(
    candidate: &EmbeddingGenerationCandidate,
    pool: &PgPool,
    client: &LlmClient,
    settings: &AiDaemonSettings,
) -> Result<usize> {
    if candidate.text_content.len() < 200 {
        ai::mark_embedding_done_without_chunks(
            pool,
            candidate.user_id,
            &candidate.bookmark_id,
            EMBEDDING_PIPELINE_VERSION,
        )
        .await?;
        return Ok(0);
    }

    let chunks = tokenizer::windowed_chunks(
        settings.embed_chunk_size,
        settings.embed_chunk_overlap,
        &candidate.text_content,
    )
    .context("Failed to create embedding text chunks")?;

    if chunks.is_empty() {
        ai::mark_embedding_done_without_chunks(
            pool,
            candidate.user_id,
            &candidate.bookmark_id,
            EMBEDDING_PIPELINE_VERSION,
        )
        .await?;
        return Ok(0);
    }

    let mut embeddings = Vec::with_capacity(chunks.len());
    for (index, chunk) in chunks.iter().enumerate() {
        let embedding = llm::embeddings_background(client, chunk)
            .await
            .with_context(|| {
                format!(
                    "Failed to generate embedding for chunk {}/{} of bookmark_id={}",
                    index + 1,
                    chunks.len(),
                    candidate.bookmark_id
                )
            })?;
        embeddings.push(embedding);
        ai::refresh_embedding_claim(
            pool,
            candidate.user_id,
            &candidate.bookmark_id,
            Utc::now() + settings.embed_claim_window,
        )
        .await?;
    }

    let stored_chunks = store_chunks_with_embeddings(
        pool,
        &candidate.bookmark_id,
        candidate.user_id,
        chunks,
        embeddings,
    )
    .await
    .context("Failed to store chunks with embeddings")?;

    ai::mark_embedding_success(
        pool,
        candidate.user_id,
        &candidate.bookmark_id,
        EMBEDDING_PIPELINE_VERSION,
    )
    .await?;

    Ok(stored_chunks.len())
}
