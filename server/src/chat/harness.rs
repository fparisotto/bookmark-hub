//! The tool-calling loop of one chat turn.

use std::future::Future;
use std::sync::Arc;

use anyhow::{bail, Result};
use rig::completion::{CompletionRequest, CompletionResponse, Message, ToolDefinition};
use rig::message::{StopReason, ToolCall, ToolChoice, ToolResultContent, UserContent};
use serde_json::Value;

const STEP_LIMIT_ANSWER: &str =
    "I reached the step limit of this turn before I had an answer. Ask again to continue.";
const REMOVED_RESULT: &str = "[result removed to save context]";

pub trait ChatModel {
    fn complete(
        &self,
        request: CompletionRequest,
    ) -> impl Future<Output = Result<CompletionResponse>> + Send;
}

pub trait ToolExecutor {
    /// Runs the tool and returns the text for the model. A failure is an
    /// error text.
    fn call(&self, name: &str, arguments: Value) -> impl Future<Output = String> + Send;
}

pub trait MessageSink {
    /// Keeps a message that the turn produced: an assistant message, or one
    /// tool result.
    fn store(&mut self, message: &Message) -> impl Future<Output = Result<()>> + Send;
}

pub struct Harness<'a> {
    pub preamble: &'a str,
    pub tools: &'a [Arc<ToolDefinition>],
    /// Maximum number of model calls in one turn.
    pub max_steps: u32,
    /// Size limit of the request history, in characters of its JSON form.
    pub context_budget_chars: usize,
}

impl Harness<'_> {
    /// Runs one turn. `history` ends with the user message of the turn.
    ///
    /// The model gets the history and the tools until it answers without a
    /// tool call. In the last allowed call it can call no tool.
    pub async fn run_turn(
        &self,
        model: &impl ChatModel,
        executor: &impl ToolExecutor,
        sink: &mut impl MessageSink,
        mut history: Vec<Message>,
    ) -> Result<()> {
        for step in 1..=self.max_steps {
            let last_step = step == self.max_steps;
            let response = model.complete(self.request(&history, last_step)).await?;
            if let StopReason::Error(error) = response.stop() {
                bail!("the model failed the reply: {error}");
            }
            let calls: Vec<ToolCall> = response.tool_calls().cloned().collect();
            if calls.is_empty() {
                let answer = response
                    .message()
                    .filter(|_| !response.text().trim().is_empty());
                let Some(answer) = answer else {
                    bail!("the model returned no answer");
                };
                return sink.store(&answer).await;
            }
            if last_step {
                break;
            }

            let message = response
                .message()
                .expect("a response with tool calls has content");
            sink.store(&message).await?;
            history.push(message);

            let mut results = Vec::with_capacity(calls.len());
            for call in &calls {
                let text = executor
                    .call(&call.function.name, call.function.arguments_value())
                    .await;
                let result = call.result(vec![ToolResultContent::text(text)]);
                sink.store(&Message::tool_results(vec![result.clone()]))
                    .await?;
                results.push(result);
            }
            history.push(Message::tool_results(results));
        }
        sink.store(&Message::assistant(STEP_LIMIT_ANSWER)).await
    }

    fn request(&self, history: &[Message], answer_only: bool) -> CompletionRequest {
        let request = CompletionRequest::from(fit_to_budget(history, self.context_budget_chars))
            .preamble(self.preamble)
            .tools(self.tools.iter().cloned());
        // The tools stay declared, because the history holds calls to them.
        if answer_only {
            request.tool_choice(ToolChoice::None)
        } else {
            request
        }
    }
}

fn size(message: &Message) -> usize {
    serde_json::to_string(message).map_or(0, |json| json.len())
}

fn is_user_text(message: &Message) -> bool {
    matches!(message, Message::User { content }
        if !content.iter().any(|part| matches!(part, UserContent::ToolResult(_))))
}

/// A copy of `history` that fits `budget_chars`, when that is possible.
///
/// First the tool results lose their content, oldest first; the newest
/// message keeps its content. Then whole turns go, oldest first; the newest
/// turn stays. A message that stays keeps its reasoning data.
fn fit_to_budget(history: &[Message], budget_chars: usize) -> Vec<Message> {
    let mut messages = history.to_vec();
    let mut total: usize = messages.iter().map(size).sum();

    let older = messages.len().saturating_sub(1);
    for message in &mut messages[..older] {
        if total <= budget_chars {
            return messages;
        }
        let before = size(message);
        let Message::User { content } = message else {
            continue;
        };
        for part in content {
            if let UserContent::ToolResult(result) = part {
                result.content = vec![ToolResultContent::text(REMOVED_RESULT)];
            }
        }
        total = total.saturating_sub(before) + size(message);
    }

    while total > budget_chars {
        let Some(next_turn) = messages.iter().skip(1).position(is_user_text) else {
            break;
        };
        let dropped: usize = messages.drain(..=next_turn).map(|m| size(&m)).sum();
        total = total.saturating_sub(dropped);
    }
    messages
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use rig::completion::{AssistantContent, AssistantMessage};
    use rig::message::{Reasoning, ToolName};
    use rig::test_utils::{MockCompletionModel, MockTurn};
    use serde_json::json;

    use super::*;

    impl ChatModel for MockCompletionModel {
        async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
            Ok(self.call(request).await?)
        }
    }

    #[derive(Default)]
    struct Tools {
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl ToolExecutor for Tools {
        async fn call(&self, name: &str, arguments: Value) -> String {
            self.calls
                .lock()
                .unwrap()
                .push((name.to_string(), arguments));
            match name {
                "search_bookmarks" => "{\"items\":[]}".to_string(),
                other => format!("error: unknown tool '{other}'"),
            }
        }
    }

    #[derive(Default)]
    struct Stored(Vec<Message>);

    impl MessageSink for Stored {
        async fn store(&mut self, message: &Message) -> Result<()> {
            self.0.push(message.clone());
            Ok(())
        }
    }

    fn tools() -> Vec<Arc<ToolDefinition>> {
        vec![Arc::new(ToolDefinition::new(
            ToolName::new("search_bookmarks").unwrap(),
            "Search",
            json!({"type": "object", "properties": {}}),
        ))]
    }

    async fn run(
        model: &MockCompletionModel,
        max_steps: u32,
        context_budget_chars: usize,
        history: Vec<Message>,
    ) -> (Result<()>, Tools, Stored) {
        let tools = tools();
        let harness = Harness {
            preamble: "You answer from bookmarks.",
            tools: &tools,
            max_steps,
            context_budget_chars,
        };
        let executor = Tools::default();
        let mut sink = Stored::default();
        let result = harness.run_turn(model, &executor, &mut sink, history).await;
        (result, executor, sink)
    }

    fn search_call(id: &str) -> MockTurn {
        MockTurn::tool_call(id, "search_bookmarks", json!({"query": "rust"}))
    }

    fn result_text(message: &Message) -> String {
        let results: Vec<_> = message.results().collect();
        assert_eq!(results.len(), 1, "one result in {message:?}");
        results[0].content[0].as_text().unwrap().to_string()
    }

    #[tokio::test]
    async fn an_answer_without_tools_ends_the_turn() {
        let model = MockCompletionModel::from_turns([MockTurn::text("The answer.")]);
        let (result, executor, sink) =
            run(&model, 12, usize::MAX, vec![Message::user("question")]).await;

        result.unwrap();
        assert!(executor.calls.lock().unwrap().is_empty());
        assert_eq!(sink.0.len(), 1);
        assert_eq!(sink.0[0].final_answer().as_deref(), Some("The answer."));

        let requests = model.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].system_instructions(),
            Some("You answer from bookmarks.")
        );
        assert_eq!(requests[0].tools.len(), 1);
        assert_eq!(requests[0].tool_choice, None);
    }

    #[tokio::test]
    async fn a_tool_call_runs_and_its_result_goes_to_the_next_request() {
        let model =
            MockCompletionModel::from_turns([search_call("call_1"), MockTurn::text("Nothing.")]);
        let (result, executor, sink) =
            run(&model, 12, usize::MAX, vec![Message::user("question")]).await;

        result.unwrap();
        assert_eq!(
            *executor.calls.lock().unwrap(),
            [("search_bookmarks".to_string(), json!({"query": "rust"}))]
        );
        assert_eq!(sink.0.len(), 3);
        assert!(matches!(&sink.0[0], Message::Assistant(m) if m.tool_calls().count() == 1));
        assert_eq!(result_text(&sink.0[1]), "{\"items\":[]}");
        assert_eq!(sink.0[2].final_answer().as_deref(), Some("Nothing."));

        let second = &model.requests()[1];
        let sent: Vec<Message> = second.chat_history.iter().map(|m| (**m).clone()).collect();
        assert_eq!(sent.len(), 4, "system, user, assistant, tool result");
        assert_eq!(sent[2], sink.0[0]);
        assert_eq!(sent[3], sink.0[1]);
    }

    #[tokio::test]
    async fn the_assistant_message_goes_back_with_its_reasoning() {
        let thinking = MockTurn::from_contents([
            AssistantContent::Reasoning(Reasoning::new("I must search first.")),
            AssistantContent::ToolCall(ToolCall::from_wire(
                "call_1",
                rig::message::ToolFunction::new(
                    ToolName::new("search_bookmarks").unwrap(),
                    json!({}),
                ),
            )),
        ]);
        let model = MockCompletionModel::from_turns([thinking, MockTurn::text("Done.")]);
        let (result, _, sink) = run(&model, 12, usize::MAX, vec![Message::user("q")]).await;

        result.unwrap();
        let Message::Assistant(stored) = &sink.0[0] else {
            panic!("an assistant message: {:?}", sink.0[0]);
        };
        assert!(
            matches!(&stored.content[0], AssistantContent::Reasoning(r) if r.text == "I must search first.")
        );
        assert!(stored.origin.is_some());
        assert_eq!(*model.requests()[1].chat_history[2], sink.0[0]);
    }

    #[tokio::test]
    async fn a_tool_error_goes_to_the_model_and_the_turn_continues() {
        let model = MockCompletionModel::from_turns([
            MockTurn::tool_call("call_1", "no_such_tool", json!({})),
            MockTurn::text("Sorry."),
        ]);
        let (result, _, sink) = run(&model, 12, usize::MAX, vec![Message::user("q")]).await;

        result.unwrap();
        assert_eq!(
            result_text(&sink.0[1]),
            "error: unknown tool 'no_such_tool'"
        );
        assert_eq!(sink.0[2].final_answer().as_deref(), Some("Sorry."));
    }

    #[tokio::test]
    async fn parallel_tool_calls_get_one_result_each() {
        let two_calls = MockTurn::from_contents(["call_1", "call_2"].map(|id| {
            AssistantContent::ToolCall(ToolCall::from_wire(
                id,
                rig::message::ToolFunction::new(
                    ToolName::new("search_bookmarks").unwrap(),
                    json!({}),
                ),
            ))
        }));
        let model = MockCompletionModel::from_turns([two_calls, MockTurn::text("Done.")]);
        let (result, executor, sink) = run(&model, 12, usize::MAX, vec![Message::user("q")]).await;

        result.unwrap();
        assert_eq!(executor.calls.lock().unwrap().len(), 2);
        assert_eq!(sink.0.len(), 4, "assistant, two results, answer");
        let second = &model.requests()[1];
        assert_eq!(second.chat_history[3].results().count(), 2);
    }

    #[tokio::test]
    async fn the_last_step_allows_no_tool_call() {
        let model = MockCompletionModel::from_turns([
            search_call("call_1"),
            search_call("call_2"),
            MockTurn::text("My best answer."),
        ]);
        let (result, executor, sink) = run(&model, 3, usize::MAX, vec![Message::user("q")]).await;

        result.unwrap();
        assert_eq!(executor.calls.lock().unwrap().len(), 2);
        assert_eq!(
            sink.0.last().unwrap().final_answer().as_deref(),
            Some("My best answer.")
        );

        let requests = model.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].tool_choice, None);
        assert_eq!(requests[2].tool_choice, Some(ToolChoice::None));
        assert_eq!(requests[2].tools.len(), 1);
    }

    #[tokio::test]
    async fn a_tool_call_in_the_last_step_is_not_stored() {
        let model = MockCompletionModel::from_turns([search_call("call_1"), search_call("call_2")]);
        let (result, executor, sink) = run(&model, 2, usize::MAX, vec![Message::user("q")]).await;

        result.unwrap();
        assert_eq!(executor.calls.lock().unwrap().len(), 1);
        assert_eq!(sink.0.len(), 3, "assistant, result, step limit answer");
        assert_eq!(sink.0[2].final_answer().as_deref(), Some(STEP_LIMIT_ANSWER));
    }

    #[tokio::test]
    async fn a_model_error_fails_the_turn() {
        let model = MockCompletionModel::from_turns([MockTurn::error("provider is down")]);
        let (result, _, sink) = run(&model, 12, usize::MAX, vec![Message::user("q")]).await;

        assert!(result.unwrap_err().to_string().contains("provider is down"));
        assert!(sink.0.is_empty());
    }

    #[tokio::test]
    async fn the_request_history_fits_the_context_budget() {
        let old_turn = [
            Message::user("old question"),
            Message::Assistant(AssistantMessage::new(vec![AssistantContent::ToolCall(
                ToolCall::from_wire(
                    "call_0",
                    rig::message::ToolFunction::new(
                        ToolName::new("search_bookmarks").unwrap(),
                        json!({}),
                    ),
                ),
            )])),
            Message::tool_result(
                rig::message::CallId::from_wire("call_0"),
                ToolName::new("search_bookmarks").unwrap(),
                "x".repeat(5_000),
            ),
            Message::assistant("old answer"),
        ];
        let mut history = old_turn.to_vec();
        history.push(Message::user("new question"));

        let model = MockCompletionModel::from_turns([MockTurn::text("Answer.")]);
        let (result, _, _) = run(&model, 12, 2_000, history.clone()).await;
        result.unwrap();
        let sent = &model.requests()[0].chat_history;
        assert_eq!(sent.len(), 6, "system and all five messages");
        assert_eq!(result_text(&sent[3]), REMOVED_RESULT);
        assert_eq!(*sent[5], Message::user("new question"));

        let model = MockCompletionModel::from_turns([MockTurn::text("Answer.")]);
        let (result, _, _) = run(&model, 12, 100, history).await;
        result.unwrap();
        let sent = &model.requests()[0].chat_history;
        assert_eq!(sent.len(), 2, "system and the newest turn");
        assert_eq!(*sent[1], Message::user("new question"));
    }

    #[test]
    fn fit_to_budget_keeps_a_history_that_fits() {
        let history = vec![Message::user("a"), Message::assistant("b")];
        assert_eq!(fit_to_budget(&history, usize::MAX), history);
    }
}
