use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RagQueryParams {
    /// Natural-language question to answer using the user's bookmark content.
    pub question: String,
    /// Max number of chunks to retrieve (default 6).
    #[serde(default)]
    pub max_chunks: Option<usize>,
    /// Minimum similarity score for a chunk to be considered (default 0.3).
    #[serde(default)]
    pub similarity_threshold: Option<f64>,
    /// Maximum tokens of context to feed the LLM (default 4096).
    #[serde(default)]
    pub max_context_tokens: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RagHistoryParams {
    /// Max number of sessions to return (default 20, max 100).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Offset for pagination.
    #[serde(default)]
    pub offset: Option<usize>,
}
