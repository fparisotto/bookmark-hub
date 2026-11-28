use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use axum_macros::debug_handler;
use shared::{
    Bookmark, BookmarkTask, Bookmarks, NewBookmark, TagCount, TagOperation, Tags, TagsWithCounters,
};
use tracing::{debug, error, info};
use url::Url;
use uuid::Uuid;

use super::Claim;
use crate::db::{bookmark, bookmark_task};
use crate::endpoints::Error;
use crate::error::Result;
use crate::AppContext;

pub fn routes() -> Router {
    Router::new()
        .route("/tags", get(get_all_tags))
        .route("/tags/{tag}", get(get_bookmarks_by_tag))
        .route("/bookmarks", get(get_bookmarks).post(new_bookmark))
        .route("/bookmarks/{id}", get(get_bookmark).delete(delete_bookmark))
        .route("/bookmarks/{id}/tags", post(set_tags).patch(append_tags))
}

#[debug_handler]
async fn get_bookmarks(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
) -> Result<Json<Bookmarks>> {
    debug!(user_id = %claims.user_id, "Fetching all bookmarks");
    let bookmarks = bookmark::get_by_user(&app_context.pool, claims.user_id).await?;
    info!(
        user_id = %claims.user_id,
        bookmark_count = %bookmarks.len(),
        "Retrieved bookmarks"
    );
    Ok(Json(Bookmarks { bookmarks }))
}

#[debug_handler]
async fn get_all_tags(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
) -> Result<Json<TagsWithCounters>> {
    debug!(user_id = %claims.user_id, "Fetching tag counts");
    let tags = bookmark::get_tag_count_by_user(&app_context.pool, claims.user_id).await?;
    let tags = tags
        .into_iter()
        .map(|(tag, count)| TagCount { tag, count })
        .collect::<Vec<_>>();
    info!(
        user_id = %claims.user_id,
        tag_count = %tags.len(),
        "Retrieved unique tags"
    );
    Ok(Json(TagsWithCounters { tags }))
}

#[debug_handler]
async fn get_bookmarks_by_tag(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(tag): Path<String>,
) -> Result<Json<Bookmarks>> {
    debug!(
        user_id = %claims.user_id,
        tag = %tag,
        "Fetching bookmarks with tag"
    );
    let tag = tag.to_lowercase();
    let bookmarks = bookmark::get_by_tag(&app_context.pool, claims.user_id, &tag).await?;
    info!(
        user_id = %claims.user_id,
        tag = %tag,
        bookmark_count = %bookmarks.len(),
        "Found bookmarks with tag"
    );
    Ok(Json(Bookmarks { bookmarks }))
}

#[debug_handler]
async fn get_bookmark(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(id): Path<String>,
) -> Result<Json<Bookmark>> {
    debug!(bookmark_id = %id, user_id = %claims.user_id, "Fetching bookmark");
    let maybe_bookmark =
        bookmark::get_with_user_data(&app_context.pool, claims.user_id, &id).await?;
    match maybe_bookmark {
        Some(bookmark) => {
            info!(
                bookmark_id = %bookmark.bookmark_id,
                url = %bookmark.url,
                "Bookmark retrieved"
            );
            Ok(Json(bookmark))
        }
        None => {
            info!(
                bookmark_id = %id,
                user_id = %claims.user_id,
                "Bookmark not found"
            );
            Err(Error::NotFound)
        }
    }
}

/// Delete a bookmark and its saved files. Returns `false` when the user has
/// no such bookmark. A failure to remove the files is logged only.
pub(crate) async fn delete_with_files(
    app_context: &AppContext,
    user_id: Uuid,
    bookmark_id: &str,
) -> Result<bool> {
    if !bookmark::delete(&app_context.pool, user_id, bookmark_id).await? {
        return Ok(false);
    }
    let static_dir = app_context
        .config
        .data_dir
        .join(user_id.to_string())
        .join(bookmark_id);
    if static_dir.exists() {
        if let Err(err) = tokio::fs::remove_dir_all(&static_dir).await {
            error!(
                bookmark_id = %bookmark_id,
                path = ?static_dir,
                error = %err,
                "Failed to remove static files for deleted bookmark"
            );
        }
    }
    Ok(true)
}

/// Queue a URL for ingestion and wake the ingestion daemon.
pub(crate) async fn queue_bookmark(
    app_context: &AppContext,
    user_id: Uuid,
    url: Url,
    mut tags: Vec<String>,
) -> Result<BookmarkTask> {
    tags.retain(|t| !t.trim().is_empty());
    let task = bookmark_task::create(&app_context.pool, user_id, url, tags).await?;
    if let Err(error) = app_context.tx_new_task.send(()) {
        error!(?error, "Failed to notify new task daemon");
    }
    info!(task_id = %task.task_id, url = %task.url, "Bookmark task created");
    Ok(task)
}

#[debug_handler]
async fn delete_bookmark(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    if delete_with_files(&app_context, claims.user_id, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Error::NotFound)
    }
}

#[debug_handler]
async fn new_bookmark(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Json(input): Json<NewBookmark>,
) -> Result<(StatusCode, Json<BookmarkTask>)> {
    let task = queue_bookmark(
        &app_context,
        claims.user_id,
        input.url,
        input.tags.unwrap_or_default(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(task)))
}

#[debug_handler]
async fn set_tags(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(bookmark_id): Path<String>,
    Json(tags): Json<Tags>,
) -> Result<Json<Bookmark>> {
    info!(
        bookmark_id = %bookmark_id,
        user_id = %claims.user_id,
        new_tags = ?tags.tags,
        "Setting tags for bookmark"
    );
    let updated = bookmark::update_tags(
        &app_context.pool,
        claims.user_id,
        &bookmark_id,
        &TagOperation::Set(tags.tags),
    )
    .await?;
    info!(bookmark_id = %bookmark_id, "Tags successfully set");
    Ok(Json(updated))
}

#[debug_handler]
async fn append_tags(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(bookmark_id): Path<String>,
    Json(tags): Json<Tags>,
) -> Result<Json<Bookmark>> {
    info!(
        bookmark_id = %bookmark_id,
        user_id = %claims.user_id,
        additional_tags = ?tags.tags,
        "Appending tags to bookmark"
    );
    let updated = bookmark::update_tags(
        &app_context.pool,
        claims.user_id,
        &bookmark_id,
        &TagOperation::Append(tags.tags),
    )
    .await?;
    info!(bookmark_id = %bookmark_id, "Tags successfully appended");
    Ok(Json(updated))
}
