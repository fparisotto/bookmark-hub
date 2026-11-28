//! Conversion between `rig` messages and stored chat rows.

use anyhow::{bail, Result};
use rig::completion::{AssistantContent, AssistantMessage, Message};
use rig::message::{
    CallId, ToolCall, ToolFunction, ToolName, ToolResult, ToolResultContent, UserContent,
};
use shared::{ChatMessage, ChatRole, ChatToolCall};
use tracing::warn;

use crate::db::chat::{NewMessage, StoredMessage};

const OPEN_CALL_RESULT: &str = "error: the turn stopped before this tool ran";

/// The row for one message of a turn: a user text, an assistant message, or
/// one tool result.
pub fn new_message(message: &Message) -> Result<NewMessage> {
    let raw = serde_json::to_value(message)?;
    let row = |role, content| NewMessage {
        role,
        content: Some(content),
        tool_calls: None,
        tool_call_id: None,
        tool_name: None,
        raw,
    };
    match message {
        Message::Assistant(assistant) => {
            let calls: Vec<_> = assistant
                .tool_calls()
                .map(|call| ChatToolCall {
                    id: call.id.wire().into_owned(),
                    name: call.function.name.to_string(),
                    arguments: call.function.arguments_value(),
                })
                .collect();
            Ok(NewMessage {
                tool_calls: (!calls.is_empty()).then_some(calls),
                ..row(ChatRole::Assistant, assistant.text())
            })
        }
        Message::User { content } => match content.as_slice() {
            [UserContent::Text(text)] => Ok(row(ChatRole::User, text.text.clone())),
            [UserContent::ToolResult(result)] => {
                let text: String = result
                    .content
                    .iter()
                    .map(|part| part.to_text("[image]"))
                    .collect();
                Ok(NewMessage {
                    tool_call_id: Some(result.call.wire().into_owned()),
                    tool_name: Some(result.name.to_string()),
                    ..row(ChatRole::Tool, text)
                })
            }
            _ => bail!("a stored user message holds one text or one tool result"),
        },
        Message::System { .. } => bail!("system messages are not stored"),
    }
}

/// The request history for the stored rows of a session.
///
/// Each message comes from `raw`, so the reasoning data of the provider goes
/// back unchanged. The results of one assistant message become one message.
/// A tool call without a stored result gets an error result, because a
/// provider refuses a history with an open call.
pub fn history(rows: Vec<StoredMessage>) -> Vec<Message> {
    let mut messages: Vec<Message> = Vec::new();
    for row in rows {
        let message = serde_json::from_value(row.raw).unwrap_or_else(|error| {
            warn!(seq = row.message.seq, %error, "Stored chat message is not readable, rebuilding it");
            rebuild(&row.message)
        });
        match (messages.last_mut(), message) {
            (Some(Message::User { content: last }), Message::User { content })
                if is_tool_results(last) && is_tool_results(&content) =>
            {
                last.extend(content)
            }
            (_, message) => messages.push(message),
        }
    }
    answer_open_calls(messages)
}

fn is_tool_results(content: &[UserContent]) -> bool {
    content
        .iter()
        .all(|part| matches!(part, UserContent::ToolResult(_)))
}

fn answer_open_calls(messages: Vec<Message>) -> Vec<Message> {
    let mut answered = Vec::with_capacity(messages.len());
    let mut messages = messages.into_iter().peekable();
    while let Some(message) = messages.next() {
        let calls: Vec<ToolCall> = match &message {
            Message::Assistant(assistant) => assistant.tool_calls().cloned().collect(),
            _ => Vec::new(),
        };
        answered.push(message);
        if calls.is_empty() {
            continue;
        }
        let mut results = match messages.peek() {
            Some(Message::User { content }) if is_tool_results(content) => match messages.next() {
                Some(Message::User { content }) => content,
                _ => unreachable!("the peeked message is a user message"),
            },
            _ => Vec::new(),
        };
        for call in calls {
            let has_result = results.iter().any(
                |part| matches!(part, UserContent::ToolResult(result) if result.call == call.id),
            );
            if !has_result {
                results.push(UserContent::ToolResult(ToolResult {
                    is_error: true,
                    ..call.result(vec![ToolResultContent::text(OPEN_CALL_RESULT)])
                }));
            }
        }
        answered.push(Message::User { content: results });
    }
    answered
}

/// A plain message from the display fields of a row, without provider data.
fn rebuild(row: &ChatMessage) -> Message {
    let content = row.content.clone().unwrap_or_default();
    let tool_name = |name: &str| {
        ToolName::new(name)
            .unwrap_or_else(|_| ToolName::new("unknown").expect("the name is not empty"))
    };
    match row.role {
        ChatRole::User => Message::user(content),
        ChatRole::Tool => Message::tool_result(
            CallId::from_wire(row.tool_call_id.clone().unwrap_or_default()),
            tool_name(row.tool_name.as_deref().unwrap_or_default()),
            content,
        ),
        ChatRole::Assistant => {
            let calls = row.tool_calls.iter().flatten().map(|call| {
                AssistantContent::ToolCall(ToolCall::from_wire(
                    call.id.clone(),
                    ToolFunction::new(tool_name(&call.name), call.arguments.clone()),
                ))
            });
            let mut parts: Vec<_> = calls.collect();
            if !content.is_empty() || parts.is_empty() {
                parts.insert(0, AssistantContent::text(content));
            }
            Message::Assistant(AssistantMessage::new(parts))
        }
    }
}

#[cfg(test)]
mod tests {
    use rig::message::Reasoning;
    use serde_json::json;

    use super::*;

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall::from_wire(
            id,
            ToolFunction::new(ToolName::new(name).unwrap(), json!({"query": "rust"})),
        )
    }

    fn result(call: &ToolCall, text: &str) -> Message {
        Message::tool_results(vec![call.result(vec![ToolResultContent::text(text)])])
    }

    fn stored(messages: &[Message]) -> Vec<StoredMessage> {
        messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let new = new_message(message).unwrap();
                StoredMessage {
                    message: ChatMessage {
                        seq: index as i32 + 1,
                        role: new.role,
                        content: new.content,
                        tool_calls: new.tool_calls,
                        tool_call_id: new.tool_call_id,
                        tool_name: new.tool_name,
                        created_at: Default::default(),
                    },
                    raw: new.raw,
                }
            })
            .collect()
    }

    #[test]
    fn new_message_fills_the_display_fields() {
        let user = new_message(&Message::user("question")).unwrap();
        assert_eq!(user.role, ChatRole::User);
        assert_eq!(user.content.as_deref(), Some("question"));

        let search = call("call_1", "search_bookmarks");
        let assistant = Message::Assistant(AssistantMessage::new(vec![
            AssistantContent::Reasoning(Reasoning::new("hidden thought")),
            AssistantContent::text("I search."),
            AssistantContent::ToolCall(search.clone()),
        ]));
        let row = new_message(&assistant).unwrap();
        assert_eq!(row.role, ChatRole::Assistant);
        assert_eq!(row.content.as_deref(), Some("I search."));
        assert_eq!(
            row.tool_calls,
            Some(vec![ChatToolCall {
                id: "call_1".to_string(),
                name: "search_bookmarks".to_string(),
                arguments: json!({"query": "rust"}),
            }])
        );

        let row = new_message(&result(&search, "found")).unwrap();
        assert_eq!(row.role, ChatRole::Tool);
        assert_eq!(row.content.as_deref(), Some("found"));
        assert_eq!(row.tool_call_id.as_deref(), Some("call_1"));
        assert_eq!(row.tool_name.as_deref(), Some("search_bookmarks"));

        assert!(new_message(&Message::system("prompt")).is_err());
    }

    #[test]
    fn history_returns_the_stored_messages_with_their_reasoning() {
        let search = call("call_1", "search_bookmarks");
        let assistant = Message::Assistant(AssistantMessage::new(vec![
            AssistantContent::Reasoning(Reasoning::new("hidden thought")),
            AssistantContent::ToolCall(search.clone()),
        ]));
        let messages = [
            Message::user("question"),
            assistant,
            result(&search, "found"),
            Message::assistant("answer"),
        ];
        assert_eq!(history(stored(&messages)), messages);
    }

    #[test]
    fn history_joins_the_results_of_one_assistant_message() {
        let first = call("call_1", "search_bookmarks");
        let second = call("call_2", "semantic_search");
        let assistant = Message::Assistant(AssistantMessage::new(vec![
            AssistantContent::ToolCall(first.clone()),
            AssistantContent::ToolCall(second.clone()),
        ]));
        let rows = stored(&[
            Message::user("question"),
            assistant,
            result(&first, "one"),
            result(&second, "two"),
        ]);

        let messages = history(rows);
        assert_eq!(messages.len(), 3);
        let texts: Vec<_> = messages[2]
            .results()
            .map(|result| result.content[0].as_text().unwrap().to_string())
            .collect();
        assert_eq!(texts, ["one", "two"]);
    }

    #[test]
    fn history_answers_a_call_that_has_no_result() {
        let first = call("call_1", "search_bookmarks");
        let second = call("call_2", "semantic_search");
        let assistant = Message::Assistant(AssistantMessage::new(vec![
            AssistantContent::ToolCall(first.clone()),
            AssistantContent::ToolCall(second.clone()),
        ]));
        let rows = stored(&[
            Message::user("question"),
            assistant.clone(),
            result(&first, "one"),
            Message::user("next question"),
        ]);

        let messages = history(rows);
        assert_eq!(messages.len(), 4);
        let results: Vec<_> = messages[2].results().collect();
        assert_eq!(results.len(), 2);
        assert!(!results[0].is_error);
        assert_eq!(results[1].call, second.id);
        assert!(results[1].is_error);
        assert_eq!(messages[3], Message::user("next question"));

        let messages = history(stored(&[Message::user("question"), assistant]));
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2].results().count(), 2);
    }

    #[test]
    fn history_rebuilds_a_row_with_an_unreadable_raw_value() {
        let search = call("call_1", "search_bookmarks");
        let assistant = Message::Assistant(AssistantMessage::new(vec![
            AssistantContent::text("I search."),
            AssistantContent::ToolCall(search.clone()),
        ]));
        let mut rows = stored(&[
            Message::user("question"),
            assistant,
            result(&search, "found"),
        ]);
        for row in &mut rows {
            row.raw = json!({"unknown": "shape"});
        }

        let messages = history(rows);
        assert_eq!(messages[0], Message::user("question"));
        let Message::Assistant(assistant) = &messages[1] else {
            panic!("an assistant message: {:?}", messages[1]);
        };
        assert_eq!(assistant.text(), "I search.");
        let calls: Vec<_> = assistant.tool_calls().collect();
        assert_eq!(calls[0].function.name, "search_bookmarks");
        let results: Vec<_> = messages[2].results().collect();
        assert_eq!(results[0].call, calls[0].id);
        assert_eq!(results[0].content[0].as_text(), Some("found"));
    }
}
