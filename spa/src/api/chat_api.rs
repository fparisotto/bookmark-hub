use gloo_net::http::{Request, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use shared::{ChatCapabilities, ChatMessages, ChatSession, ChatSessions, NewChatMessage};
use uuid::Uuid;

const BASE_URL: &str = "/api/v1/chat";

fn authorized(request: RequestBuilder, token: &str) -> RequestBuilder {
    request.header("Authorization", &format!("Bearer {token}"))
}

async fn failure(response: Response) -> String {
    let status = response.status();
    match response.text().await {
        Ok(body) if !body.is_empty() => format!("{body} (status {status})"),
        _ => format!("The server returned status {status}."),
    }
}

async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T, String> {
    if !response.ok() {
        return Err(failure(response).await);
    }
    response.json().await.map_err(|error| error.to_string())
}

async fn get<T: DeserializeOwned>(token: &str, path: &str) -> Result<T, String> {
    let response = authorized(Request::get(&format!("{BASE_URL}{path}")), token)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    read_json(response).await
}

pub async fn capabilities(token: &str) -> Result<ChatCapabilities, String> {
    get(token, "/capabilities").await
}

pub async fn list_sessions(token: &str) -> Result<Vec<ChatSession>, String> {
    let sessions: ChatSessions = get(token, "/sessions").await?;
    Ok(sessions.sessions)
}

pub async fn create_session(token: &str) -> Result<ChatSession, String> {
    let response = authorized(Request::post(&format!("{BASE_URL}/sessions")), token)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    read_json(response).await
}

pub async fn delete_session(token: &str, session_id: Uuid) -> Result<(), String> {
    let url = format!("{BASE_URL}/sessions/{session_id}");
    let response = authorized(Request::delete(&url), token)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.ok() || response.status() == 404 {
        Ok(())
    } else {
        Err(failure(response).await)
    }
}

/// The messages of the session with a `seq` greater than `after`, and the
/// status of the session.
pub async fn list_messages(
    token: &str,
    session_id: Uuid,
    after: i32,
) -> Result<ChatMessages, String> {
    get(
        token,
        &format!("/sessions/{session_id}/messages?after={after}"),
    )
    .await
}

/// Adds a user message. The server then runs the turn; read its messages
/// with `list_messages`.
pub async fn post_message(token: &str, session_id: Uuid, content: String) -> Result<(), String> {
    let url = format!("{BASE_URL}/sessions/{session_id}/messages");
    let response = authorized(Request::post(&url), token)
        .json(&NewChatMessage { content })
        .map_err(|error| error.to_string())?
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if response.ok() {
        Ok(())
    } else {
        Err(failure(response).await)
    }
}
