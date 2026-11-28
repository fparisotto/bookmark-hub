//! How the OpenRouter wire sends a stored assistant message back. These
//! tests pin the `rig` behavior that the harness depends on: the history
//! holds each assistant message as the provider returned it.

use rig::completion::{CompletionRequest, CompletionResponse, Message};
use rig::message::ToolResultContent;
use rig::providers::openai::wire::OPENROUTER;
use rig::providers::openai::OpenAIConfig;
use rig::test_utils::RecordingHttpClient;
use rig::Model;
use serde_json::{json, Value};

use super::history;
use crate::db::chat::StoredMessage;
use crate::tools::{harness_tools, WebTools};

const DEEPSEEK: &str = "deepseek/deepseek-v4.1-flash";

fn reply(message: Value, finish_reason: &str) -> String {
    json!({
        "id": "gen-1",
        "model": DEEPSEEK,
        "choices": [{"index": 0, "finish_reason": finish_reason, "message": message}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })
    .to_string()
}

/// Sends `history` to `model` with the harness tools, and returns the
/// response with the messages of the request body. The wire sends tool
/// calls as text when the request declares no tools.
async fn call(model: &str, reply: String, history: Vec<Message>) -> (CompletionResponse, Value) {
    let no_web = WebTools::new(None, None, None).unwrap();
    let http = RecordingHttpClient::new(reply);
    let wire = OpenAIConfig::with_key(&OPENROUTER, "key").chat(model);
    let response = Model::new(wire, http.clone())
        .call(
            CompletionRequest::from(history)
                .tools(super::tool_definitions(harness_tools(&no_web)).unwrap()),
        )
        .await
        .expect("the scripted reply decodes");
    let requests = http.requests();
    let body: Value = serde_json::from_slice(&requests[0].body).expect("the body is JSON");
    (response, body["messages"].clone())
}

/// The history after one tool step, read back from stored rows.
async fn stored_tool_step() -> Vec<Message> {
    let details = json!([
        {"type": "reasoning.text", "text": "I must search.", "signature": "sig-1", "index": 0}
    ]);
    let tool_step = reply(
        json!({
            "role": "assistant",
            "content": null,
            "reasoning": "I must search.",
            "reasoning_details": details,
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "search_bookmarks", "arguments": "{\"query\":\"rust\"}"},
            }],
        }),
        "tool_calls",
    );
    let question = Message::user("What do I have about Rust?");
    let (response, _) = call(DEEPSEEK, tool_step, vec![question.clone()]).await;

    let assistant = response.message().expect("the reply has content");
    let calls: Vec<_> = response.tool_calls().collect();
    let result = Message::tool_results(vec![
        calls[0].result(vec![ToolResultContent::text("{\"items\":[]}")])
    ]);

    let rows = [question, assistant, result]
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let new = history::new_message(message).unwrap();
            StoredMessage {
                message: shared::ChatMessage {
                    seq: index as i32 + 1,
                    role: new.role,
                    content: new.content,
                    tool_calls: new.tool_calls,
                    tool_call_id: new.tool_call_id,
                    tool_name: new.tool_name,
                    created_at: Default::default(),
                },
                // The database returns the value after a JSON round trip.
                raw: serde_json::from_str(&new.raw.to_string()).unwrap(),
            }
        })
        .collect();
    history::history(rows)
}

fn answer() -> String {
    reply(json!({"role": "assistant", "content": "Nothing."}), "stop")
}

#[tokio::test]
async fn the_same_model_gets_its_reasoning_data_back() {
    let history = stored_tool_step().await;
    let (_, messages) = call(DEEPSEEK, answer(), history).await;

    let assistant = &messages[1];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["reasoning_details"][0]["signature"], "sig-1");
    assert_eq!(assistant["reasoning_details"][0]["text"], "I must search.");
    assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "call_1");
}

#[tokio::test]
async fn another_model_gets_the_message_without_the_provider_data() {
    let history = stored_tool_step().await;
    let (response, messages) = call("z-ai/glm-5.3-flash", answer(), history).await;

    let assistant = &messages[1];
    assert_eq!(assistant["role"], "assistant");
    assert!(
        assistant.get("reasoning_details").is_none(),
        "a signature of another model must not go out: {assistant}"
    );
    assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
    assert_eq!(
        assistant["tool_calls"][0]["function"]["name"],
        "search_bookmarks"
    );
    assert_eq!(messages[2]["tool_call_id"], "call_1");
    assert_eq!(response.text(), "Nothing.");
}
