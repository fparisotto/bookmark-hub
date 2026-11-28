//! Tool functions shared by the MCP server and the chat harness.
//!
//! Each tool takes the user from [`ToolCtx`], never from its arguments.

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::error::Error as AppError;
use crate::AppContext;

pub mod bookmark;
pub mod params;
pub mod web;

pub use bookmark::*;
pub use web::WebTools;

pub struct ToolCtx<'a> {
    pub app: &'a AppContext,
    pub user_id: Uuid,
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0}")]
    InvalidParams(String),
    #[error("{0}")]
    NotFound(String),
    /// A service that a tool calls failed. The text is for the model.
    #[error("{0}")]
    Upstream(String),
    #[error(transparent)]
    App(#[from] AppError),
}

impl From<anyhow::Error> for ToolError {
    fn from(error: anyhow::Error) -> Self {
        Self::App(AppError::Anyhow(error))
    }
}

pub type ToolResult = Result<Value, ToolError>;

/// A tool as the chat model sees it.
pub struct HarnessTool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema of the arguments.
    pub parameters: Value,
}

/// Size limit of one tool result in the harness, in characters.
const MAX_RESULT_CHARS: usize = 8_000;
/// Chunks have up to `AI_EMBED_CHUNK_SIZE` tokens each, so a useful
/// `semantic_search` result needs more room than the other results.
const SEMANTIC_MAX_RESULT_CHARS: usize = 24_000;
/// `read_bookmark` and `web_fetch` limit their own text. This limit only
/// leaves room for the JSON escapes.
const READ_MAX_RESULT_CHARS: usize = 3 * READ_MAX_CHARS;

fn schema<P: JsonSchema>() -> Value {
    schemars::schema_for!(P).to_value()
}

fn no_parameters() -> Value {
    serde_json::json!({ "type": "object", "properties": {} })
}

/// The read-only tools of the chat harness. A web tool is in the list only
/// when `web` has its service, so a tool that is not enabled does not exist
/// for the model.
pub fn harness_tools(web: &WebTools) -> Vec<HarnessTool> {
    let mut tools = vec![
        HarnessTool {
            name: "search_bookmarks",
            description: SEARCH_BOOKMARKS_DESCRIPTION,
            parameters: schema::<params::SearchBookmarksParams>(),
        },
        HarnessTool {
            name: "semantic_search",
            description: SEMANTIC_SEARCH_DESCRIPTION,
            parameters: schema::<params::SemanticSearchParams>(),
        },
        HarnessTool {
            name: "get_bookmark",
            description: GET_BOOKMARK_DESCRIPTION,
            parameters: schema::<params::GetBookmarkParams>(),
        },
        HarnessTool {
            name: "read_bookmark",
            description: READ_BOOKMARK_DESCRIPTION,
            parameters: schema::<params::ReadBookmarkParams>(),
        },
        HarnessTool {
            name: "list_tags",
            description: LIST_TAGS_DESCRIPTION,
            parameters: no_parameters(),
        },
    ];
    if web.search_enabled() {
        tools.push(HarnessTool {
            name: "web_search",
            description: web::WEB_SEARCH_DESCRIPTION,
            parameters: schema::<params::WebSearchParams>(),
        });
    }
    if web.fetch_enabled() {
        tools.push(HarnessTool {
            name: "web_fetch",
            description: web::WEB_FETCH_DESCRIPTION,
            parameters: schema::<params::WebFetchParams>(),
        });
    }
    tools
}

fn decode<P: DeserializeOwned>(arguments: Value) -> Result<P, ToolError> {
    serde_json::from_value(arguments)
        .map_err(|e| ToolError::InvalidParams(format!("invalid arguments: {e}")))
}

/// Runs one harness tool and returns the text for the model. A failure
/// becomes an error text, so the model can correct the call.
pub async fn call_harness_tool(ctx: &ToolCtx<'_>, name: &str, arguments: Value) -> String {
    match run_harness_tool(ctx, name, arguments).await {
        Ok(text) => text,
        Err(error) => {
            if let ToolError::App(error) = &error {
                tracing::warn!(tool = name, ?error, "harness tool failed");
            }
            format!("error: {error}")
        }
    }
}

async fn run_harness_tool(
    ctx: &ToolCtx<'_>,
    name: &str,
    arguments: Value,
) -> Result<String, ToolError> {
    let (value, max_chars, hint) = match name {
        "search_bookmarks" => (
            search_bookmarks(ctx, decode(arguments)?).await?,
            MAX_RESULT_CHARS,
            "Use offset to get the entries that follow.",
        ),
        "semantic_search" => (
            semantic_search(ctx, decode(arguments)?).await?,
            SEMANTIC_MAX_RESULT_CHARS,
            "The matches with the lowest scores are left out.",
        ),
        "get_bookmark" => (
            get_bookmark(ctx, decode(arguments)?).await?,
            MAX_RESULT_CHARS,
            "",
        ),
        "read_bookmark" => (
            read_bookmark(ctx, decode(arguments)?).await?,
            READ_MAX_RESULT_CHARS,
            "",
        ),
        "list_tags" => (
            list_tags(ctx).await?,
            MAX_RESULT_CHARS,
            "Use search_bookmarks with a tag filter to check one tag.",
        ),
        "web_search" if ctx.app.web.search_enabled() => (
            ctx.app.web.search(decode(arguments)?).await?,
            MAX_RESULT_CHARS,
            "Use a query with more exact words.",
        ),
        "web_fetch" if ctx.app.web.fetch_enabled() => (
            ctx.app.web.fetch(decode(arguments)?).await?,
            READ_MAX_RESULT_CHARS,
            "",
        ),
        other => return Err(ToolError::InvalidParams(format!("unknown tool '{other}'"))),
    };
    Ok(limit_result(value, max_chars, hint))
}

fn char_len(value: &Value) -> usize {
    value.to_string().chars().count()
}

/// Serializes `value` in at most about `max_chars` characters. A result that
/// is too long loses entries from the end of its largest lists, and a
/// `truncated` field says which. Each list keeps its first entry. A result
/// that is still too long is cut as text.
fn limit_result(mut value: Value, max_chars: usize, hint: &str) -> String {
    let full_len = char_len(&value);
    if full_len <= max_chars {
        return value.to_string();
    }

    if let Some(object) = value.as_object_mut() {
        const NOTE_RESERVE: usize = 200;
        let mut excess = (full_len + NOTE_RESERVE + hint.len()).saturating_sub(max_chars);
        let mut notes = Vec::new();
        while excess > 0 {
            let largest = object
                .iter_mut()
                .filter_map(|(key, field)| Some((key, field.as_array_mut()?)))
                .filter(|(_, items)| items.len() > 1)
                .max_by_key(|(_, items)| items.iter().map(char_len).sum::<usize>());
            let Some((key, items)) = largest else { break };
            let total = items.len();
            while excess > 0 && items.len() > 1 {
                let item = items.pop().expect("the list has more than one entry");
                excess = excess.saturating_sub(char_len(&item) + 1);
            }
            notes.push(format!(
                "'{key}' has the first {} of {total} entries",
                items.len()
            ));
        }
        if !notes.is_empty() {
            let note = format!("{}. {hint}", notes.join("; "));
            object.insert("truncated".to_string(), Value::String(note.trim().into()));
        }
    }

    let text = value.to_string();
    if text.chars().count() <= max_chars {
        return text;
    }
    let cut: String = text.chars().take(max_chars).collect();
    format!("{cut}\n[result cut at {max_chars} characters]")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::params::{ReadBookmarkParams, SearchBookmarksParams, SemanticSearchParams};
    use super::*;

    #[test]
    fn decode_applies_defaults_and_reports_errors() {
        let p: SemanticSearchParams = decode(json!({"query": "rust"})).unwrap();
        assert_eq!(p.query, "rust");
        assert_eq!(p.limit, None);
        assert_eq!(p.min_score, None);

        let p: ReadBookmarkParams =
            decode(json!({"bookmark_id": "b", "offset": 10, "max_chars": 20})).unwrap();
        assert_eq!((p.offset, p.max_chars), (Some(10), Some(20)));

        let p: SearchBookmarksParams = decode(json!({})).unwrap();
        assert!(p.query.is_none() && p.tags.is_none());

        let error = decode::<SemanticSearchParams>(json!({"limit": 3})).unwrap_err();
        assert!(error.to_string().starts_with("invalid arguments: "));
        let error = decode::<ReadBookmarkParams>(json!({"bookmark_id": "b", "offset": -1}));
        assert!(matches!(error, Err(ToolError::InvalidParams(_))));
    }

    #[test]
    fn harness_tools_are_read_only_and_have_object_schemas() {
        let tools = harness_tools(&WebTools::new(None, None, None).unwrap());
        let names: Vec<_> = tools.iter().map(|tool| tool.name).collect();
        assert_eq!(
            names,
            [
                "search_bookmarks",
                "semantic_search",
                "get_bookmark",
                "read_bookmark",
                "list_tags"
            ]
        );
        for tool in &tools {
            assert_eq!(tool.parameters["type"], "object", "{}", tool.name);
        }
        let search = &tools[1].parameters;
        assert_eq!(search["required"], json!(["query"]));
    }

    #[test]
    fn limit_result_keeps_a_small_result() {
        let value = json!({"items": [1, 2, 3], "total": 3});
        assert_eq!(limit_result(value.clone(), 100, "hint"), value.to_string());
    }

    #[test]
    fn limit_result_drops_entries_from_the_end_of_the_largest_list() {
        let items: Vec<_> = (0..50)
            .map(|i| json!({"id": i, "text": "x".repeat(100)}))
            .collect();
        let value = json!({"items": items, "tags": ["a", "b"], "total": 50});

        let text = limit_result(value, 2_000, "Use offset.");
        assert!(text.chars().count() <= 2_000);

        let limited: Value = serde_json::from_str(&text).unwrap();
        let kept = limited["items"].as_array().unwrap();
        assert!(!kept.is_empty() && kept.len() < 50);
        assert_eq!(kept[0]["id"], 0);
        assert_eq!(limited["tags"], json!(["a", "b"]));
        assert_eq!(limited["total"], 50);
        assert_eq!(
            limited["truncated"],
            format!(
                "'items' has the first {} of 50 entries. Use offset.",
                kept.len()
            )
        );
    }

    #[test]
    fn limit_result_cuts_text_when_no_list_can_shrink() {
        let value = json!({"text": "é".repeat(500)});
        let text = limit_result(value, 100, "");
        let (cut, marker) = text.split_once('\n').unwrap();
        assert_eq!(cut.chars().count(), 100);
        assert_eq!(marker, "[result cut at 100 characters]");
    }

    #[test]
    fn limit_result_cuts_one_entry_that_is_too_long() {
        let value = json!({"matches": [{"chunk_text": "x".repeat(5_000)}]});
        let text = limit_result(value, 1_000, "hint");
        assert!(text.ends_with("[result cut at 1000 characters]"));
        assert!(text.chars().count() < 1_100);
    }
}
