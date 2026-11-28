use std::str::FromStr;

use anyhow::Context;
use serde_json::Value;
use shared::{ChatMessage, ChatRole, ChatSession, ChatSessionStatus, ChatToolCall};
use tokio_postgres::Row;
use uuid::Uuid;

use super::PgPool;
use crate::error::Result;

const SESSION_COLUMNS: &str = "session_id, title, status, error, created_at, updated_at";
const MESSAGE_COLUMNS: &str =
    "seq, role, content, tool_calls, tool_call_id, tool_name, raw, created_at";

/// A message to store. `raw` is what the harness sends back to the model.
/// The other fields are for display and for a rebuild of the message when
/// `raw` cannot be read.
#[derive(Debug, Clone, PartialEq)]
pub struct NewMessage {
    pub role: ChatRole,
    pub content: Option<String>,
    pub tool_calls: Option<Vec<ChatToolCall>>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub raw: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredMessage {
    pub message: ChatMessage,
    pub raw: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStart {
    Started,
    /// Another turn of the session runs.
    Running,
    NotFound,
}

fn session_from_row(row: &Row) -> Result<ChatSession> {
    let status: String = row.try_get("status")?;
    Ok(ChatSession {
        session_id: row.try_get("session_id")?,
        title: row.try_get("title")?,
        status: ChatSessionStatus::from_str(&status)
            .with_context(|| format!("unknown chat session status '{status}'"))?,
        error: row.try_get("error")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn message_from_row(row: &Row) -> Result<StoredMessage> {
    let role: String = row.try_get("role")?;
    let tool_calls: Option<Value> = row.try_get("tool_calls")?;
    Ok(StoredMessage {
        message: ChatMessage {
            seq: row.try_get("seq")?,
            role: ChatRole::from_str(&role)
                .with_context(|| format!("unknown chat role '{role}'"))?,
            content: row.try_get("content")?,
            tool_calls: tool_calls
                .map(serde_json::from_value)
                .transpose()
                .context("stored tool calls have an unknown shape")?,
            tool_call_id: row.try_get("tool_call_id")?,
            tool_name: row.try_get("tool_name")?,
            created_at: row.try_get("created_at")?,
        },
        raw: row.try_get("raw")?,
    })
}

pub async fn create_session(pool: &PgPool, user_id: Uuid) -> Result<ChatSession> {
    let sql = format!("INSERT INTO chat_session (user_id) VALUES ($1) RETURNING {SESSION_COLUMNS}");
    let row = pool.get().await?.query_one(&sql, &[&user_id]).await?;
    session_from_row(&row)
}

/// The sessions of the user, the one with the newest activity first.
pub async fn list_sessions(pool: &PgPool, user_id: Uuid) -> Result<Vec<ChatSession>> {
    let sql = format!(
        "SELECT {SESSION_COLUMNS} FROM chat_session WHERE user_id = $1 \
         ORDER BY updated_at DESC, session_id"
    );
    pool.get()
        .await?
        .query(&sql, &[&user_id])
        .await?
        .iter()
        .map(session_from_row)
        .collect()
}

pub async fn get_session(
    pool: &PgPool,
    user_id: Uuid,
    session_id: Uuid,
) -> Result<Option<ChatSession>> {
    let sql = format!(
        "SELECT {SESSION_COLUMNS} FROM chat_session WHERE user_id = $1 AND session_id = $2"
    );
    pool.get()
        .await?
        .query_opt(&sql, &[&user_id, &session_id])
        .await?
        .as_ref()
        .map(session_from_row)
        .transpose()
}

pub async fn delete_session(pool: &PgPool, user_id: Uuid, session_id: Uuid) -> Result<bool> {
    let deleted = pool
        .get()
        .await?
        .execute(
            "DELETE FROM chat_session WHERE user_id = $1 AND session_id = $2",
            &[&user_id, &session_id],
        )
        .await?;
    Ok(deleted > 0)
}

/// Marks the session as running, unless a turn runs already. A session
/// without a title gets `title`.
pub async fn start_turn(
    pool: &PgPool,
    user_id: Uuid,
    session_id: Uuid,
    title: &str,
) -> Result<TurnStart> {
    let client = pool.get().await?;
    let started = client
        .execute(
            "UPDATE chat_session \
             SET status = 'running', error = NULL, updated_at = now(), \
                 title = CASE WHEN title = '' THEN $3 ELSE title END \
             WHERE user_id = $1 AND session_id = $2 AND status <> 'running'",
            &[&user_id, &session_id, &title],
        )
        .await?;
    if started > 0 {
        return Ok(TurnStart::Started);
    }
    let exists = client
        .query_opt(
            "SELECT 1 FROM chat_session WHERE user_id = $1 AND session_id = $2",
            &[&user_id, &session_id],
        )
        .await?
        .is_some();
    Ok(if exists {
        TurnStart::Running
    } else {
        TurnStart::NotFound
    })
}

/// Ends the running turn: status `error` with the text when `error` is set,
/// status `idle` otherwise.
pub async fn finish_turn(pool: &PgPool, session_id: Uuid, error: Option<&str>) -> Result<()> {
    pool.get()
        .await?
        .execute(
            "UPDATE chat_session \
             SET status = CASE WHEN $2::text IS NULL THEN 'idle' ELSE 'error' END, \
                 error = $2, updated_at = now() \
             WHERE session_id = $1",
            &[&session_id, &error],
        )
        .await?;
    Ok(())
}

/// Sets every running session to `error`. For the server start: the tasks
/// that ran those turns are gone.
pub async fn fail_running_sessions(pool: &PgPool) -> Result<u64> {
    Ok(pool
        .get()
        .await?
        .execute(
            "UPDATE chat_session \
             SET status = 'error', error = 'The server restarted during this turn.', \
                 updated_at = now() \
             WHERE status = 'running'",
            &[],
        )
        .await?)
}

/// Adds the message at the end of the session and returns its `seq`. The
/// running status of the session gives one writer for each session.
pub async fn append_message(pool: &PgPool, session_id: Uuid, message: &NewMessage) -> Result<i32> {
    let tool_calls = message
        .tool_calls
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .context("tool calls serialization failed")?;
    let row = pool
        .get()
        .await?
        .query_one(
            "INSERT INTO chat_message \
                 (session_id, seq, role, content, tool_calls, tool_call_id, tool_name, raw) \
             SELECT $1, COALESCE(MAX(seq), 0) + 1, $2::text, $3::text, $4::jsonb, $5::text, \
                 $6::text, $7::jsonb \
             FROM chat_message WHERE session_id = $1 \
             RETURNING seq",
            &[
                &session_id,
                &message.role.as_ref(),
                &message.content,
                &tool_calls,
                &message.tool_call_id,
                &message.tool_name,
                &message.raw,
            ],
        )
        .await?;
    Ok(row.try_get(0)?)
}

/// The messages of the session with `seq` greater than `after_seq`, in
/// order.
pub async fn list_messages(
    pool: &PgPool,
    session_id: Uuid,
    after_seq: i32,
) -> Result<Vec<StoredMessage>> {
    let sql = format!(
        "SELECT {MESSAGE_COLUMNS} FROM chat_message \
         WHERE session_id = $1 AND seq > $2 ORDER BY seq"
    );
    pool.get()
        .await?
        .query(&sql, &[&session_id, &after_seq])
        .await?
        .iter()
        .map(message_from_row)
        .collect()
}
