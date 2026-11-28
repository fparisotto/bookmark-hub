use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetBookmarkParams {
    /// The bookmark identifier (not the URL).
    pub bookmark_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateBookmarkParams {
    /// URL to save. A background daemon fetches and indexes the page content.
    pub url: String,
    /// Optional tags to attach to the bookmark. Empty strings are ignored.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteBookmarkParams {
    pub bookmark_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetBookmarksByTagParams {
    /// Tag to filter by (case-insensitive).
    pub tag: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetTagsParams {
    pub bookmark_id: String,
    /// Tags that will replace the bookmark's current tags.
    pub tags: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AppendTagsParams {
    pub bookmark_id: String,
    /// Tags to add to the bookmark. Existing tags are preserved.
    pub tags: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchBookmarksParams {
    /// Full-text search query (websearch syntax). Omit to list bookmarks.
    #[serde(default)]
    pub query: Option<String>,
    /// Tags to filter by. Combined with `tags_filter_type`.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// How to combine `tags`: "and", "or", "any" (ignore tags), or "untagged".
    /// Defaults to "or".
    #[serde(default)]
    pub tags_filter_type: Option<String>,
    /// Max number of results (default 20, maximum 100).
    #[serde(default)]
    pub limit: Option<i32>,
    /// Offset for pagination.
    #[serde(default)]
    pub offset: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListTasksParams {
    /// Case-insensitive substring to filter task URLs by.
    #[serde(default)]
    pub url: Option<String>,
    /// Task status to filter by: "pending", "done", or "fail".
    #[serde(default)]
    pub status: Option<String>,
    /// Tags to filter tasks by (all must be present).
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Page size (default 25).
    #[serde(default)]
    pub page_size: Option<u8>,
    /// Last task id of the previous page (tasks are ordered newest first).
    #[serde(default)]
    pub last_task_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadBookmarkParams {
    pub bookmark_id: String,
    /// Position of the first character to return (default 0).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Number of characters to return (default and maximum 8000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WebSearchParams {
    /// Search query for the public web.
    pub query: String,
    /// Max number of results (default 8, maximum 20).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WebFetchParams {
    /// Address of the page. It must start with http:// or https://.
    pub url: String,
    /// Position of the first character to return (default 0).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Number of characters to return (default and maximum 8000).
    #[serde(default)]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SemanticSearchParams {
    /// Topic or question to search for, in natural language.
    pub query: String,
    /// Max number of chunks (default 6, maximum 20).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Minimum similarity score from 0 to 1 (default 0.3).
    #[serde(default)]
    pub min_score: Option<f64>,
}
