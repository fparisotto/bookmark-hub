use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Extension, Json, Router};
use axum_macros::debug_handler;
use rig::completion::Message;
use serde::Deserialize;
use shared::{ChatCapabilities, ChatMessages, ChatSession, ChatSessions, NewChatMessage};
use uuid::Uuid;

use super::Claim;
use crate::chat::{self, history};
use crate::db::chat::{self as chat_db, TurnStart};
use crate::error::{Error, Result};
use crate::{tools, AppContext};

pub fn routes() -> Router {
    Router::new()
        .route("/capabilities", get(capabilities))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{id}", delete(delete_session))
        .route(
            "/sessions/{id}/messages",
            get(list_messages).post(post_message),
        )
}

fn require_llm(app_context: &AppContext) -> Result<()> {
    if app_context.llm_client.is_some() {
        return Ok(());
    }
    Err(Error::bad_request([(
        "llm",
        "AI features are not available. LLM provider is not configured.",
    )]))
}

#[debug_handler]
async fn capabilities(
    _claims: Claim,
    Extension(app_context): Extension<AppContext>,
) -> Json<ChatCapabilities> {
    let enabled = app_context.llm_client.is_some();
    let tools = if enabled {
        tools::harness_tools(&app_context.web)
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect()
    } else {
        Vec::new()
    };
    Json(ChatCapabilities { enabled, tools })
}

#[debug_handler]
async fn list_sessions(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
) -> Result<Json<ChatSessions>> {
    let sessions = chat_db::list_sessions(&app_context.pool, claims.user_id).await?;
    Ok(Json(ChatSessions { sessions }))
}

#[debug_handler]
async fn create_session(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
) -> Result<(StatusCode, Json<ChatSession>)> {
    require_llm(&app_context)?;
    let session = chat_db::create_session(&app_context.pool, claims.user_id).await?;
    Ok((StatusCode::CREATED, Json(session)))
}

#[debug_handler]
async fn delete_session(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(session_id): Path<Uuid>,
) -> Result<StatusCode> {
    if chat_db::delete_session(&app_context.pool, claims.user_id, session_id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Error::NotFound)
    }
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    /// Return the messages with a `seq` greater than this value.
    #[serde(default)]
    after: i32,
}

#[debug_handler]
async fn list_messages(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(session_id): Path<Uuid>,
    Query(query): Query<MessagesQuery>,
) -> Result<Json<ChatMessages>> {
    // The status is read first. A client that sees `idle` then has every
    // message of the turn.
    let session = chat_db::get_session(&app_context.pool, claims.user_id, session_id)
        .await?
        .ok_or(Error::NotFound)?;
    let messages = chat_db::list_messages(&app_context.pool, session_id, query.after)
        .await?
        .into_iter()
        .map(|stored| stored.message)
        .collect();
    Ok(Json(ChatMessages {
        status: session.status,
        error: session.error,
        messages,
    }))
}

/// Stores the user message and starts the turn. The client reads the result
/// through `GET .../messages`.
#[debug_handler]
async fn post_message(
    claims: Claim,
    Extension(app_context): Extension<AppContext>,
    Path(session_id): Path<Uuid>,
    Json(new_message): Json<NewChatMessage>,
) -> Result<StatusCode> {
    require_llm(&app_context)?;
    let content = new_message.content.trim();
    if content.is_empty() {
        return Err(Error::unprocessable_entity([(
            "content",
            "must not be empty",
        )]));
    }

    let pool = &app_context.pool;
    let title = chat::title_for(content);
    match chat_db::start_turn(pool, claims.user_id, session_id, &title).await? {
        TurnStart::Started => {}
        TurnStart::NotFound => return Err(Error::NotFound),
        TurnStart::Running => {
            return Err(Error::Conflict {
                message: "A turn of this session runs. Wait until it ends.".to_string(),
            })
        }
    }

    let row = history::new_message(&Message::user(content))?;
    if let Err(error) = chat_db::append_message(pool, session_id, &row).await {
        chat_db::finish_turn(pool, session_id, Some("The message was not stored.")).await?;
        return Err(error);
    }
    chat::spawn_session_turn(app_context.clone(), claims.user_id, session_id);
    Ok(StatusCode::ACCEPTED)
}
