use std::time::Duration;

use anyhow::{bail, Result};
use rig::operation::{Completion, Embedding};
use rig::providers::anthropic::AnthropicConfig;
use rig::providers::gemini::GeminiConfig;
use rig::providers::ollama::OllamaConfig;
use rig::providers::openai::wire::OPENROUTER;
use rig::providers::openai::OpenAIConfig;
use rig::DynModel;
use rig_reqwest::ReqwestClient;
use secrecy::{ExposeSecret, SecretString};

use super::{LlmClient, RetrySettings};
use crate::LlmParams;

const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";

fn ollama_config(params: &LlmParams) -> OllamaConfig {
    let url = params
        .ollama_url
        .as_ref()
        .map(|u| u.as_str())
        .unwrap_or(DEFAULT_OLLAMA_URL);
    OllamaConfig::new().with_base_url(url)
}

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

fn http_client(params: &LlmParams) -> Result<ReqwestClient> {
    let timeout = params
        .llm_request_timeout_secs
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_REQUEST_TIMEOUT);
    Ok(reqwest::Client::builder().timeout(timeout).build()?.into())
}

fn required_key<'a>(key: Option<&'a SecretString>, message: &str) -> Result<&'a str> {
    key.map(ExposeSecret::expose_secret)
        .ok_or_else(|| anyhow::anyhow!("{message}"))
}

/// Build an LlmClient from configuration params.
/// Returns None if no text model is configured (AI features disabled).
pub async fn build_llm_client(params: &LlmParams) -> Result<Option<LlmClient>> {
    let text_model = match &params.llm_text_model {
        Some(m) => m.clone(),
        None => return Ok(None),
    };

    let text = build_text_model(params, &text_model)?;
    let (chat_model, chat) = match &params.llm_chat_model {
        Some(model) => (model.clone(), build_text_model(params, model)?),
        None => (text_model.clone(), text.clone()),
    };
    let limiter = std::sync::Arc::new(super::LlmLimiter::new(params));

    let emb_provider = params
        .llm_embedding_provider
        .as_deref()
        .unwrap_or(&params.llm_provider);
    let embedding_model = params
        .llm_embedding_model
        .clone()
        .unwrap_or_else(|| text_model.clone());
    let embedding_ndims =
        resolve_embedding_dimensions(params, emb_provider, &embedding_model).await?;
    let embedding = build_embedding_model(
        emb_provider,
        params,
        &embedding_model,
        Some(embedding_ndims),
    )?;

    Ok(Some(LlmClient {
        text_model,
        text,
        chat_model,
        chat,
        embedding_provider: emb_provider.to_string(),
        embedding_model,
        embedding_ndims,
        embedding,
        limiter,
        retry: RetrySettings {
            base_delay: Duration::from_millis(params.llm_retry_base_delay_ms),
            max_delay: Duration::from_millis(params.llm_retry_max_delay_ms),
            max_attempts: 2,
        },
    }))
}

async fn resolve_embedding_dimensions(
    params: &LlmParams,
    provider: &str,
    model: &str,
) -> Result<usize> {
    if let Some(dimensions) = params.llm_embedding_dimension {
        return Ok(dimensions);
    }

    if let Some(dimensions) = infer_embedding_dimensions(provider, model) {
        return Ok(dimensions);
    }

    let probe = build_embedding_model(provider, params, model, None)?
        .embed_text("dimension probe")
        .await?;
    Ok(probe.vec.len())
}

fn infer_embedding_dimensions(provider: &str, model: &str) -> Option<usize> {
    match provider {
        "openai" => match model {
            "text-embedding-3-large" => Some(3072),
            "text-embedding-3-small" | "text-embedding-ada-002" => Some(1536),
            _ => None,
        },
        "gemini" => match model {
            "gemini-embedding-001" => Some(3072),
            "text-embedding-004" => Some(768),
            _ => None,
        },
        "ollama" => match model {
            "all-minilm" => Some(384),
            "nomic-embed-text" => Some(768),
            _ => None,
        },
        "openrouter" => match model {
            "google/gemini-embedding-001" | "openai/text-embedding-3-large" => Some(3072),
            "openai/text-embedding-3-small" | "openai/text-embedding-ada-002" => Some(1536),
            _ => None,
        },
        _ => None,
    }
}

fn build_text_model(params: &LlmParams, model: &str) -> Result<DynModel<Completion>> {
    let http = http_client(params)?;
    let model = match params.llm_provider.as_str() {
        "ollama" => ollama_config(params)
            .connect(http)
            .completion(model)
            .erase(),
        "openai" => {
            let key = required_key(
                params.openai_api_key.as_ref(),
                "OPENAI_API_KEY required for openai provider",
            )?;
            OpenAIConfig::new(key)
                .connect(http)
                .completion(model)
                .erase()
        }
        "anthropic" => {
            let key = required_key(
                params.anthropic_api_key.as_ref(),
                "ANTHROPIC_API_KEY required for anthropic provider",
            )?;
            AnthropicConfig::new(key)
                .connect(http)
                .completion(model)
                .erase()
        }
        "gemini" => {
            let key = required_key(
                params.gemini_api_key.as_ref(),
                "GEMINI_API_KEY required for gemini provider",
            )?;
            GeminiConfig::new(key)
                .connect(http)
                .completion(model)
                .erase()
        }
        "openrouter" => {
            let key = required_key(
                params.openrouter_api_key.as_ref(),
                "OPENROUTER_API_KEY required for openrouter provider",
            )?;
            OpenAIConfig::with_key(&OPENROUTER, key)
                .connect(http)
                .chat(model)
                .erase()
        }
        other => bail!("Unknown LLM_PROVIDER: {other}"),
    };
    Ok(model)
}

/// The embedding provider reads `LLM_EMBEDDING_API_KEY` when set, and the
/// provider's own API key otherwise.
fn build_embedding_model(
    provider: &str,
    params: &LlmParams,
    model: &str,
    ndims: Option<usize>,
) -> Result<DynModel<Embedding>> {
    let http = http_client(params)?;
    let embedding_key = params.llm_embedding_api_key.as_ref();
    let model = match provider {
        "ollama" => ollama_config(params)
            .connect(http)
            .embedding(model, ndims)
            .erase(),
        "openai" => {
            let key = required_key(
                embedding_key.or(params.openai_api_key.as_ref()),
                "OPENAI_API_KEY or LLM_EMBEDDING_API_KEY required for openai embeddings",
            )?;
            OpenAIConfig::new(key)
                .connect(http)
                .embedding(model, ndims)
                .erase()
        }
        "gemini" => {
            let key = required_key(
                embedding_key.or(params.gemini_api_key.as_ref()),
                "GEMINI_API_KEY or LLM_EMBEDDING_API_KEY required for gemini embeddings",
            )?;
            GeminiConfig::new(key)
                .connect(http)
                .embedding(model, ndims)
                .erase()
        }
        "openrouter" => {
            let key = required_key(
                embedding_key.or(params.openrouter_api_key.as_ref()),
                "OPENROUTER_API_KEY or LLM_EMBEDDING_API_KEY required for openrouter embeddings",
            )?;
            OpenAIConfig::with_key(&OPENROUTER, key)
                .connect(http)
                .embedding(model, ndims)
                .erase()
        }
        other => bail!(
            "Provider '{other}' does not support embeddings. Use LLM_EMBEDDING_PROVIDER to select ollama, openai, gemini, or openrouter for embeddings."
        ),
    };
    Ok(model)
}
