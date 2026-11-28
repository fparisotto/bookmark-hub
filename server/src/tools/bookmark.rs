use anyhow::Context;
use serde::Serialize;
use serde_json::{json, Value};
use shared::{
    BookmarkTaskSearchRequest, BookmarkTaskStatus, Bookmarks, SearchRequest, TagCount, TagFilter,
    TagOperation, TagsWithCounters,
};
use url::Url;
use uuid::Uuid;

use super::params::{
    AppendTagsParams, CreateBookmarkParams, DeleteBookmarkParams, GetBookmarkParams,
    GetBookmarksByTagParams, ListTasksParams, ReadBookmarkParams, SearchBookmarksParams,
    SemanticSearchParams, SetTagsParams,
};
use super::{ToolCtx, ToolError, ToolResult};
use crate::db::{bookmark, bookmark_task, chunks, search, PgPool};
use crate::endpoints::bookmark::{delete_with_files, queue_bookmark};
use crate::llm;

const SEARCH_MAX_LIMIT: i32 = 100;
pub const READ_MAX_CHARS: usize = 8_000;
const SEMANTIC_DEFAULT_LIMIT: usize = 6;
const SEMANTIC_MAX_LIMIT: usize = 20;
const SEMANTIC_DEFAULT_MIN_SCORE: f64 = 0.3;

pub const AI_NOT_AVAILABLE: &str = "AI features are not available: LLM provider is not configured.";

pub const GET_BOOKMARK_DESCRIPTION: &str =
    "Fetch the metadata and summary of a single bookmark by its identifier.";
pub const LIST_TAGS_DESCRIPTION: &str =
    "List all tags used by the authenticated user, with the number of bookmarks using each tag.";
pub const SEARCH_BOOKMARKS_DESCRIPTION: &str = "Full-text (keyword) search with a tag filter over \
    the authenticated user's bookmarks. Use it for exact words, names and tags. Returns matched \
    bookmarks with a match snippet, an aggregate of tags, and the total count.";
pub const READ_BOOKMARK_DESCRIPTION: &str = "Read the stored text of one bookmark. Returns at \
    most `max_chars` characters from `offset`; `next_offset` is set while more text is left.";
pub const SEMANTIC_SEARCH_DESCRIPTION: &str = "Search the authenticated user's bookmarks by \
    meaning. Use it for a topic or a question whose words can differ from the text. Returns the \
    best text chunks with their bookmark and a similarity score. Bookmarks with less than 200 \
    characters of text are not indexed here; search_bookmarks finds them. Requires an LLM \
    provider.";

fn to_value<T: Serialize>(value: &T) -> ToolResult {
    Ok(serde_json::to_value(value).context("tool result serialization failed")?)
}

fn not_found() -> ToolError {
    ToolError::NotFound("bookmark not found".to_string())
}

pub async fn list_bookmarks(ctx: &ToolCtx<'_>) -> ToolResult {
    let bookmarks = bookmark::get_by_user(&ctx.app.pool, ctx.user_id).await?;
    to_value(&Bookmarks { bookmarks })
}

pub async fn get_bookmark(ctx: &ToolCtx<'_>, p: GetBookmarkParams) -> ToolResult {
    let bookmark = bookmark::get_with_user_data(&ctx.app.pool, ctx.user_id, &p.bookmark_id)
        .await?
        .ok_or_else(not_found)?;
    to_value(&bookmark)
}

pub async fn create_bookmark(ctx: &ToolCtx<'_>, p: CreateBookmarkParams) -> ToolResult {
    let url =
        Url::parse(&p.url).map_err(|e| ToolError::InvalidParams(format!("invalid url: {e}")))?;
    let task = queue_bookmark(ctx.app, ctx.user_id, url, p.tags.unwrap_or_default()).await?;
    to_value(&task)
}

pub async fn delete_bookmark(ctx: &ToolCtx<'_>, p: DeleteBookmarkParams) -> ToolResult {
    if !delete_with_files(ctx.app, ctx.user_id, &p.bookmark_id).await? {
        return Err(not_found());
    }
    Ok(Value::String("deleted".to_string()))
}

pub async fn list_tags(ctx: &ToolCtx<'_>) -> ToolResult {
    let tags = bookmark::get_tag_count_by_user(&ctx.app.pool, ctx.user_id)
        .await?
        .into_iter()
        .map(|(tag, count)| TagCount { tag, count })
        .collect();
    to_value(&TagsWithCounters { tags })
}

pub async fn get_bookmarks_by_tag(ctx: &ToolCtx<'_>, p: GetBookmarksByTagParams) -> ToolResult {
    let bookmarks = bookmark::get_by_tag(&ctx.app.pool, ctx.user_id, &p.tag.to_lowercase()).await?;
    to_value(&Bookmarks { bookmarks })
}

pub async fn set_tags(ctx: &ToolCtx<'_>, p: SetTagsParams) -> ToolResult {
    update_tags(ctx, &p.bookmark_id, TagOperation::Set(p.tags)).await
}

pub async fn append_tags(ctx: &ToolCtx<'_>, p: AppendTagsParams) -> ToolResult {
    update_tags(ctx, &p.bookmark_id, TagOperation::Append(p.tags)).await
}

async fn update_tags(ctx: &ToolCtx<'_>, bookmark_id: &str, operation: TagOperation) -> ToolResult {
    let updated =
        bookmark::update_tags(&ctx.app.pool, ctx.user_id, bookmark_id, &operation).await?;
    to_value(&updated)
}

/// Builds the database request. `limit` and `offset` go into the SQL text, so
/// they are clamped to values that Postgres accepts.
fn search_request(p: SearchBookmarksParams) -> Result<SearchRequest, ToolError> {
    let tags = p.tags.map(|tags| {
        tags.iter()
            .map(|tag| tag.to_lowercase())
            .collect::<Vec<_>>()
    });
    let tags_filter = match (tags, p.tags_filter_type.as_deref()) {
        (_, Some("untagged")) => TagFilter::Untagged,
        (_, Some("any")) | (None, Some("and" | "or") | None) => TagFilter::Any,
        (Some(tags), Some("and")) => TagFilter::And(tags),
        (Some(tags), Some("or") | None) => TagFilter::Or(tags),
        (_, Some(other)) => {
            return Err(ToolError::InvalidParams(format!(
                "unknown tags_filter_type '{other}'"
            )));
        }
    };
    Ok(SearchRequest {
        query: p.query,
        tags_filter: Some(tags_filter),
        limit: p.limit.map(|limit| limit.clamp(1, SEARCH_MAX_LIMIT)),
        offset: p.offset.map(|offset| offset.max(0)),
    })
}

pub async fn search_bookmarks(ctx: &ToolCtx<'_>, p: SearchBookmarksParams) -> ToolResult {
    let request = search_request(p)?;
    let response = search::search(&ctx.app.pool, ctx.user_id, &request).await?;
    to_value(&response)
}

fn parse_task_status(s: &str) -> Result<BookmarkTaskStatus, ToolError> {
    match s.to_lowercase().as_str() {
        "pending" => Ok(BookmarkTaskStatus::Pending),
        "done" => Ok(BookmarkTaskStatus::Done),
        "fail" => Ok(BookmarkTaskStatus::Fail),
        other => Err(ToolError::InvalidParams(format!(
            "unknown status '{other}'"
        ))),
    }
}

pub async fn list_tasks(ctx: &ToolCtx<'_>, p: ListTasksParams) -> ToolResult {
    let status = p.status.as_deref().map(parse_task_status).transpose()?;
    let last_task_id = p
        .last_task_id
        .as_deref()
        .map(str::parse::<Uuid>)
        .transpose()
        .map_err(|e| ToolError::InvalidParams(format!("invalid last_task_id: {e}")))?;
    let request = BookmarkTaskSearchRequest {
        url: p.url,
        status,
        tags: p.tags,
        from_created_at: None,
        to_created_at: None,
        page_size: p.page_size,
        last_task_id,
    };
    let response = bookmark_task::search(&ctx.app.pool, ctx.user_id, &request).await?;
    to_value(&response)
}

/// Cuts the window `[offset, offset + max_chars)` out of `text`, counted in
/// characters.
fn text_window(
    bookmark_id: &str,
    text: &str,
    offset: Option<usize>,
    max_chars: Option<usize>,
) -> Value {
    let offset = offset.unwrap_or(0);
    let max_chars = max_chars.unwrap_or(READ_MAX_CHARS).clamp(1, READ_MAX_CHARS);
    let total_chars = text.chars().count();
    let window: String = text.chars().skip(offset).take(max_chars).collect();
    let end = offset.saturating_add(max_chars);
    json!({
        "bookmark_id": bookmark_id,
        "offset": offset,
        "total_chars": total_chars,
        "next_offset": (end < total_chars).then_some(end),
        "text": window,
    })
}

pub async fn read_bookmark(ctx: &ToolCtx<'_>, p: ReadBookmarkParams) -> ToolResult {
    let text = bookmark::get_text_content(&ctx.app.pool, ctx.user_id, &p.bookmark_id)
        .await?
        .ok_or_else(not_found)?;
    Ok(text_window(&p.bookmark_id, &text, p.offset, p.max_chars))
}

pub async fn semantic_search(ctx: &ToolCtx<'_>, p: SemanticSearchParams) -> ToolResult {
    let Some(client) = &ctx.app.llm_client else {
        return Err(ToolError::InvalidParams(AI_NOT_AVAILABLE.to_string()));
    };
    if p.query.trim().is_empty() {
        return Err(ToolError::InvalidParams("query is empty".to_string()));
    }
    let embedding = llm::embeddings_interactive(client, &p.query)
        .await
        .context("failed to embed the search query")?;
    semantic_matches(
        &ctx.app.pool,
        ctx.user_id,
        embedding,
        client.embedding_ndims,
        p.limit,
        p.min_score,
    )
    .await
}

/// The database part of `semantic_search`: the chunks nearest to
/// `query_embedding`, best first.
pub async fn semantic_matches(
    pool: &PgPool,
    user_id: Uuid,
    query_embedding: Vec<f32>,
    embedding_dimensions: usize,
    limit: Option<usize>,
    min_score: Option<f64>,
) -> ToolResult {
    let limit = limit
        .unwrap_or(SEMANTIC_DEFAULT_LIMIT)
        .clamp(1, SEMANTIC_MAX_LIMIT);
    let min_score = min_score.unwrap_or(SEMANTIC_DEFAULT_MIN_SCORE);
    if !min_score.is_finite() {
        return Err(ToolError::InvalidParams(
            "min_score is not a number".to_string(),
        ));
    }
    let matches = chunks::search_similar_chunks(
        pool,
        user_id,
        query_embedding,
        embedding_dimensions,
        limit,
        min_score,
    )
    .await?
    .into_iter()
    .map(|m| {
        json!({
            "bookmark_id": m.bookmark.bookmark_id,
            "title": m.bookmark.title,
            "url": m.bookmark.url,
            "chunk_index": m.chunk.chunk_index,
            "chunk_text": m.chunk.chunk_text,
            "score": m.similarity_score,
        })
    })
    .collect::<Vec<_>>();
    Ok(json!({ "matches": matches }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search_params(args: Value) -> SearchBookmarksParams {
        serde_json::from_value(args).unwrap()
    }

    #[test]
    fn search_request_clamps_limit_and_offset() {
        let request = search_request(search_params(json!({"limit": -5, "offset": -1}))).unwrap();
        assert_eq!(request.limit, Some(1));
        assert_eq!(request.offset, Some(0));

        let request = search_request(search_params(json!({"limit": 100_000}))).unwrap();
        assert_eq!(request.limit, Some(SEARCH_MAX_LIMIT));
        assert_eq!(request.offset, None);
    }

    #[test]
    fn search_request_maps_the_tag_filter() {
        let request = search_request(search_params(json!({"tags": ["Rust"]}))).unwrap();
        assert!(matches!(request.tags_filter, Some(TagFilter::Or(tags)) if tags == ["rust"]));

        let request = search_request(search_params(
            json!({"tags": ["a"], "tags_filter_type": "and"}),
        ))
        .unwrap();
        assert!(matches!(request.tags_filter, Some(TagFilter::And(_))));

        let request = search_request(search_params(json!({"query": "x"}))).unwrap();
        assert!(matches!(request.tags_filter, Some(TagFilter::Any)));

        let error = search_request(search_params(json!({"tags_filter_type": "xor"})));
        assert!(matches!(error, Err(ToolError::InvalidParams(_))));
    }

    #[test]
    fn text_window_pages_through_the_text() {
        let text = "aé😀".repeat(4);

        let first = text_window("b", &text, None, Some(5));
        assert_eq!(first["text"], "aé😀aé");
        assert_eq!(first["total_chars"], 12);
        assert_eq!(first["next_offset"], 5);

        let last = text_window("b", &text, Some(10), Some(5));
        assert_eq!(last["text"], "é😀");
        assert_eq!(last["next_offset"], Value::Null);

        let past_end = text_window("b", &text, Some(50), None);
        assert_eq!(past_end["text"], "");
        assert_eq!(past_end["next_offset"], Value::Null);
    }

    #[test]
    fn text_window_caps_max_chars() {
        let text = "x".repeat(READ_MAX_CHARS + 10);
        let window = text_window("b", &text, None, Some(usize::MAX));
        assert_eq!(window["text"].as_str().unwrap().len(), READ_MAX_CHARS);
        assert_eq!(window["next_offset"], READ_MAX_CHARS);
    }
}
