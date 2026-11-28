use chrono::{DateTime, Utc};
use deadpool_postgres::GenericClient;
use futures::TryFutureExt;
use postgres_from_row::FromRow;
use postgres_types::ToSql;
use serde::{Deserialize, Serialize};
use shared::{Bookmark, SearchRequest, SearchResponse, SearchResultItem, TagCount, TagFilter};
use tokio::try_join;
use tracing::{debug, warn};
use uuid::Uuid;

use super::PgPool;
use crate::error::{Error, Result};

#[derive(Debug, Serialize, Deserialize, FromRow)]
struct RowTagCount {
    tag: String,
    count: i64,
}

impl From<RowTagCount> for TagCount {
    fn from(value: RowTagCount) -> Self {
        Self {
            tag: value.tag,
            count: value.count,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
struct RowSearchResultItem {
    bookmark_id: String,
    user_id: Uuid,
    url: String,
    domain: String,
    title: String,
    search_match: Option<String>,
    tags: Option<Vec<String>>,
    summary: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: Option<DateTime<Utc>>,
}

impl From<RowSearchResultItem> for Bookmark {
    fn from(value: RowSearchResultItem) -> Self {
        Self {
            bookmark_id: value.bookmark_id,
            url: value.url,
            domain: value.domain,
            title: value.title,
            user_id: value.user_id,
            tags: value.tags,
            summary: value.summary,
            created_at: value.created_at,
            updated_at: value.updated_at,
        }
    }
}

impl From<RowSearchResultItem> for SearchResultItem {
    fn from(value: RowSearchResultItem) -> Self {
        Self {
            search_match: value.search_match.clone(),
            bookmark: value.into(),
        }
    }
}

pub async fn search(
    pool: &PgPool,
    user_id: Uuid,
    request: &SearchRequest,
) -> Result<SearchResponse> {
    let mut client = pool.get().await?;
    let transaction = client.transaction().await?;

    let f_search = run_search(&transaction, user_id, request).map_err(|e| {
        warn!("Search query fail");
        e
    });
    let f_aggregation = run_aggregation(&transaction, user_id, request).map_err(|e| {
        warn!("Aggregation query fail");
        e
    });
    let f_total = run_total(&transaction, user_id, request).map_err(|e| {
        warn!("Total query fail");
        e
    });
    let (items, tags, total) = try_join!(f_search, f_aggregation, f_total)?;

    transaction.commit().await?;

    Ok(SearchResponse { items, tags, total })
}

struct Filters<'a> {
    clause: String,
    params: Vec<&'a (dyn ToSql + Sync)>,
    /// Position of the full-text query parameter, when the request has one.
    query_idx: Option<usize>,
}

fn build_filters<'a>(user_id: &'a Uuid, request: &'a SearchRequest) -> Filters<'a> {
    let mut params: Vec<&(dyn ToSql + Sync)> = vec![user_id];
    let mut filters = vec![format!("b.user_id = ${}", params.len())];

    let query_idx = request.query.as_ref().map(|query| {
        params.push(query);
        params.len()
    });
    if let Some(idx) = query_idx {
        filters.push(format!(
            "b.search_tokens @@ websearch_to_tsquery('english', ${idx})"
        ));
    }

    match &request.tags_filter {
        Some(TagFilter::And(tags)) => {
            params.push(tags);
            filters.push(format!("b.tags @> ${}", params.len()));
        }
        Some(TagFilter::Or(tags)) => {
            params.push(tags);
            filters.push(format!("b.tags && ${}", params.len()));
        }
        Some(TagFilter::Untagged) => {
            filters
                .push("(b.tags IS NULL OR coalesce(array_length(b.tags, 1), 0) = 0)".to_string());
        }
        Some(TagFilter::Any) | None => {}
    }

    Filters {
        clause: format!("WHERE {}", filters.join(" AND ")),
        params,
        query_idx,
    }
}

async fn run_total(
    client: &impl GenericClient,
    user_id: Uuid,
    request: &SearchRequest,
) -> Result<u64> {
    let filters = build_filters(&user_id, request);
    let sql = format!("SELECT COUNT(1) FROM bookmark b {}", filters.clause);

    debug!(?sql, "Total query");
    let row = client.query_one(&sql, &filters.params).await?;
    let total: i64 = row.try_get(0)?;
    Ok(total as u64)
}

async fn run_aggregation(
    client: &impl GenericClient,
    user_id: Uuid,
    request: &SearchRequest,
) -> Result<Vec<TagCount>> {
    let filters = build_filters(&user_id, request);
    let sql = format!(
        "WITH tags AS (SELECT unnest(b.tags) AS tag FROM bookmark b {}) \
         SELECT tag, count(1) AS count FROM tags t GROUP BY tag",
        filters.clause
    );

    debug!(?sql, "Aggregation query");

    client
        .query(&sql, &filters.params)
        .await?
        .iter()
        .map(|row| {
            RowTagCount::try_from_row(row)
                .map(TagCount::from)
                .map_err(Error::from)
        })
        .collect::<Result<Vec<_>>>()
}

async fn run_search(
    client: &impl GenericClient,
    user_id: Uuid,
    request: &SearchRequest,
) -> Result<Vec<SearchResultItem>> {
    let filters = build_filters(&user_id, request);
    let (select_clause, order_by_clause) = match filters.query_idx {
        Some(idx) => (
            format!(
                "ts_headline('english', b.text_content, websearch_to_tsquery('english', ${idx}), \
                 'StartSel=<mark>, StopSel=</mark>') AS search_match, b.*"
            ),
            format!(
                "ORDER BY ts_rank(b.search_tokens, websearch_to_tsquery('english', ${idx})) DESC"
            ),
        ),
        None => (
            "NULL::text AS search_match, b.*".to_string(),
            "ORDER BY b.created_at DESC".to_string(),
        ),
    };
    let limit_clause = format!("LIMIT {}", request.limit.unwrap_or(20));
    let offset_clause = request
        .offset
        .map(|offset| format!("OFFSET {offset}"))
        .unwrap_or_default();
    let sql = format!(
        "SELECT {select_clause} FROM bookmark b {} {order_by_clause} {limit_clause} {offset_clause}",
        filters.clause
    );

    debug!(?sql, "Search query");

    client
        .query(&sql, &filters.params)
        .await?
        .iter()
        .map(|row| {
            RowSearchResultItem::try_from_row(row)
                .map(SearchResultItem::from)
                .map_err(Error::from)
        })
        .collect::<Result<Vec<_>>>()
}
