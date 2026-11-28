#![cfg(feature = "integration-tests")]

mod common;

use common::test_db::TestDatabase;
use serde_json::json;
use server::db::chat::{self, NewMessage, TurnStart};
use shared::{ChatRole, ChatSessionStatus, ChatToolCall};
use uuid::Uuid;

fn user_message(text: &str) -> NewMessage {
    NewMessage {
        role: ChatRole::User,
        content: Some(text.to_string()),
        tool_calls: None,
        tool_call_id: None,
        tool_name: None,
        raw: json!({"role": "user", "text": text}),
    }
}

#[tokio::test]
async fn sessions_belong_to_one_user() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;
    let other_user_id = db.create_user().await?;

    let session = chat::create_session(&db.pool, user_id).await?;
    assert_eq!(session.title, "");
    assert_eq!(session.status, ChatSessionStatus::Idle);
    assert_eq!(session.error, None);

    let id = session.session_id;
    assert_eq!(chat::list_sessions(&db.pool, user_id).await?, [session]);
    assert!(chat::list_sessions(&db.pool, other_user_id)
        .await?
        .is_empty());
    assert!(chat::get_session(&db.pool, other_user_id, id)
        .await?
        .is_none());
    assert_eq!(
        chat::start_turn(&db.pool, other_user_id, id, "x").await?,
        TurnStart::NotFound
    );
    assert!(!chat::delete_session(&db.pool, other_user_id, id).await?);

    chat::append_message(&db.pool, id, &user_message("hello")).await?;
    assert!(chat::delete_session(&db.pool, user_id, id).await?);
    assert!(chat::get_session(&db.pool, user_id, id).await?.is_none());
    assert!(chat::list_messages(&db.pool, id, 0).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_session_runs_one_turn_at_a_time() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;
    let id = chat::create_session(&db.pool, user_id).await?.session_id;

    assert_eq!(
        chat::start_turn(&db.pool, user_id, id, "First question").await?,
        TurnStart::Started
    );
    assert_eq!(
        chat::start_turn(&db.pool, user_id, id, "Second question").await?,
        TurnStart::Running
    );
    let session = chat::get_session(&db.pool, user_id, id).await?.unwrap();
    assert_eq!(session.status, ChatSessionStatus::Running);
    assert_eq!(session.title, "First question");

    chat::finish_turn(&db.pool, id, Some("the model failed")).await?;
    let session = chat::get_session(&db.pool, user_id, id).await?.unwrap();
    assert_eq!(session.status, ChatSessionStatus::Error);
    assert_eq!(session.error.as_deref(), Some("the model failed"));

    assert_eq!(
        chat::start_turn(&db.pool, user_id, id, "Third question").await?,
        TurnStart::Started
    );
    let session = chat::get_session(&db.pool, user_id, id).await?.unwrap();
    assert_eq!(session.title, "First question");
    assert_eq!(session.error, None);

    chat::finish_turn(&db.pool, id, None).await?;
    let session = chat::get_session(&db.pool, user_id, id).await?.unwrap();
    assert_eq!(session.status, ChatSessionStatus::Idle);
    Ok(())
}

#[tokio::test]
async fn a_restart_fails_the_running_sessions() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;
    let running = chat::create_session(&db.pool, user_id).await?.session_id;
    let idle = chat::create_session(&db.pool, user_id).await?.session_id;
    chat::start_turn(&db.pool, user_id, running, "q").await?;

    assert_eq!(chat::fail_running_sessions(&db.pool).await?, 1);

    let session = chat::get_session(&db.pool, user_id, running)
        .await?
        .unwrap();
    assert_eq!(session.status, ChatSessionStatus::Error);
    assert!(session.error.is_some());
    let session = chat::get_session(&db.pool, user_id, idle).await?.unwrap();
    assert_eq!(session.status, ChatSessionStatus::Idle);
    Ok(())
}

#[tokio::test]
async fn messages_keep_their_order_and_fields() -> anyhow::Result<()> {
    let db = TestDatabase::new().await?;
    let user_id = db.create_user().await?;
    let id = chat::create_session(&db.pool, user_id).await?.session_id;

    let call = ChatToolCall {
        id: "call_1".to_string(),
        name: "search_bookmarks".to_string(),
        arguments: json!({"query": "rust"}),
    };
    let assistant = NewMessage {
        role: ChatRole::Assistant,
        content: Some(String::new()),
        tool_calls: Some(vec![call.clone()]),
        tool_call_id: None,
        tool_name: None,
        raw: json!({"role": "assistant", "reasoning": {"signature": "abc"}}),
    };
    let tool = NewMessage {
        role: ChatRole::Tool,
        content: Some("{\"items\":[]}".to_string()),
        tool_calls: None,
        tool_call_id: Some("call_1".to_string()),
        tool_name: Some("search_bookmarks".to_string()),
        raw: json!({"role": "user", "tool_result": "call_1"}),
    };

    assert_eq!(
        chat::append_message(&db.pool, id, &user_message("q")).await?,
        1
    );
    assert_eq!(chat::append_message(&db.pool, id, &assistant).await?, 2);
    assert_eq!(chat::append_message(&db.pool, id, &tool).await?, 3);

    let stored = chat::list_messages(&db.pool, id, 0).await?;
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[0].message.role, ChatRole::User);
    assert_eq!(stored[0].message.content.as_deref(), Some("q"));
    assert_eq!(stored[1].message.tool_calls, Some(vec![call]));
    assert_eq!(stored[1].raw, assistant.raw);
    assert_eq!(stored[2].message.tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(
        stored[2].message.tool_name.as_deref(),
        Some("search_bookmarks")
    );

    let later = chat::list_messages(&db.pool, id, 2).await?;
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].message.seq, 3);

    let other = chat::create_session(&db.pool, user_id).await?.session_id;
    assert_eq!(
        chat::append_message(&db.pool, other, &user_message("a")).await?,
        1
    );

    let missing = chat::append_message(&db.pool, Uuid::new_v4(), &user_message("a")).await;
    assert!(missing.is_err());
    Ok(())
}
