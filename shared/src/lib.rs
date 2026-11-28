use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use strum_macros::{AsRefStr, EnumString};
use url::Url;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserProfile {
    pub user_id: Uuid,
    pub username: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct SignUpRequest {
    pub username: String,
    pub password: SecretString,
    pub password_confirmation: SecretString,
}

#[derive(Debug, Serialize)]
pub struct SignUpResponse {
    pub id: Uuid,
    pub username: String,
}

#[derive(Debug, Deserialize)]
pub struct SignInRequest {
    pub username: String,
    pub password: SecretString,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct SignInResponse {
    pub user_id: Uuid,
    pub username: String,
    pub access_token: String,
    pub token_type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub bookmark_id: String,
    pub user_id: Uuid,
    pub url: String,
    pub domain: String,
    pub title: String,
    pub tags: Option<Vec<String>>,
    pub summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewBookmarkRequest {
    pub url: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewBookmarkResponse {
    pub task_id: Uuid,
    pub url: String,
    pub tags: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Default, EnumString, Serialize, Deserialize)]
pub enum SearchType {
    #[default]
    #[strum(ascii_case_insensitive)]
    Query,

    #[strum(ascii_case_insensitive)]
    Phrase,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub bookmark: Bookmark,
    pub search_match: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TagFilter {
    And(Vec<String>),
    Or(Vec<String>),
    Any,
    Untagged,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: Option<String>,
    pub tags_filter: Option<TagFilter>,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub items: Vec<SearchResultItem>,
    pub tags: Vec<TagCount>,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TagCount {
    pub tag: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagsWithCounters {
    pub tags: Vec<TagCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tags {
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Bookmarks {
    pub bookmarks: Vec<Bookmark>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewBookmark {
    pub url: Url,
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub enum TagOperation {
    Set(Vec<String>),
    Append(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, EnumString, AsRefStr, Default)]
pub enum BookmarkTaskStatus {
    #[default]
    Done,
    Pending,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookmarkTask {
    pub task_id: Uuid,
    pub user_id: Uuid,
    pub url: String,
    pub status: BookmarkTaskStatus,
    pub tags: Option<Vec<String>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub next_delivery: DateTime<Utc>,
    pub retries: Option<i16>,
    pub fail_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct BookmarkTaskSearchRequest {
    pub url: Option<String>,
    pub status: Option<BookmarkTaskStatus>,
    pub tags: Option<Vec<String>>,
    pub from_created_at: Option<DateTime<Utc>>,
    pub to_created_at: Option<DateTime<Utc>>,
    pub page_size: Option<u8>,
    pub last_task_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookmarkTaskSearchResponse {
    pub tasks: Vec<BookmarkTask>,
    pub has_more: bool,
    pub total_count: Option<usize>,
}

// RAG (Retrieval-Augmented Generation) types

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookmarkChunk {
    pub chunk_id: Uuid,
    pub bookmark_id: String,
    pub user_id: Uuid,
    pub chunk_text: String,
    pub chunk_index: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagSession {
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub question: String,
    pub answer: Option<String>,
    pub relevant_chunks: Vec<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Configuration for hybrid search combining vector similarity with full-text
/// search
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HybridSearchConfig {
    /// Enable hybrid search (combines vector + FTS)
    pub enabled: bool,
    /// Use Reciprocal Rank Fusion for combining scores (default: true)
    pub use_rrf: Option<bool>,
    /// RRF k parameter (default: 60)
    pub rrf_k: Option<u32>,
    /// Weight for vector similarity in weighted average mode (when use_rrf is
    /// false)
    pub vector_weight: Option<f64>,
    /// Weight for FTS score in weighted average mode (when use_rrf is false)
    pub fts_weight: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagQueryRequest {
    pub question: String,
    pub max_chunks: Option<usize>,
    pub similarity_threshold: Option<f64>,
    /// Maximum tokens for context (default: 4096)
    pub max_context_tokens: Option<usize>,
    /// Hybrid search configuration
    pub hybrid_search: Option<HybridSearchConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagQueryResponse {
    pub session_id: Uuid,
    pub question: String,
    pub answer: String,
    pub relevant_chunks: Vec<RagChunkMatch>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagChunkMatch {
    pub chunk: BookmarkChunk,
    pub bookmark: Bookmark,
    pub similarity_score: f64,
    pub relevance_explanation: Option<String>,
    /// Vector similarity score (populated when hybrid search is enabled)
    pub vector_score: Option<f64>,
    /// Full-text search score (populated when hybrid search is enabled)
    pub fts_score: Option<f64>,
    /// Combined score from hybrid search (RRF or weighted average)
    pub combined_score: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagChunkInfo {
    pub chunk: BookmarkChunk,
    pub bookmark: Bookmark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagSessionWithSources {
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub question: String,
    pub answer: Option<String>,
    pub sources: Vec<RagChunkInfo>,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagHistoryRequest {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagHistoryResponse {
    pub sessions: Vec<RagSessionWithSources>,
    pub total_count: usize,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, EnumString, AsRefStr,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ChatSessionStatus {
    #[default]
    Idle,
    /// A turn runs. The session accepts no new message.
    Running,
    /// The last turn failed. The session accepts a new message.
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatSession {
    pub session_id: Uuid,
    pub title: String,
    pub status: ChatSessionStatus,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatSessions {
    pub sessions: Vec<ChatSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, EnumString, AsRefStr)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ChatRole {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub seq: i32,
    pub role: ChatRole,
    /// Text of a user or assistant message, result of a tool call.
    pub content: Option<String>,
    /// The tool calls of an assistant message.
    pub tool_calls: Option<Vec<ChatToolCall>>,
    /// Tool messages: the call that this message answers.
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessages {
    pub status: ChatSessionStatus,
    pub error: Option<String>,
    pub messages: Vec<ChatMessage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewChatMessage {
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatCapabilities {
    /// False when the server has no LLM provider.
    pub enabled: bool,
    /// Names of the tools that the chat model can call.
    pub tools: Vec<String>,
}
