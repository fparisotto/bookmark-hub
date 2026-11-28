use std::collections::HashMap;
use std::rc::Rc;

use shared::{
    ChatCapabilities, ChatMessage, ChatMessages, ChatRole, ChatSession, ChatSessionStatus,
    ChatToolCall,
};
use uuid::Uuid;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlTextAreaElement};
use yew::platform::spawn_local;
use yew::prelude::*;
use yew_hooks::prelude::*;

use crate::api::chat_api;
use crate::components::atoms::markdown_render::MarkdownRender;
use crate::router::{self, AppRoute};
use crate::user_session::UserSession;

const POLL_INTERVAL_MS: u32 = 1_000;

#[derive(Clone, PartialEq, Default)]
struct ChatState {
    capabilities: Option<ChatCapabilities>,
    sessions: Vec<ChatSession>,
    /// The session that `messages` belong to.
    session_id: Option<Uuid>,
    messages: Vec<ChatMessage>,
    status: ChatSessionStatus,
    /// Why the last turn of the session failed.
    turn_error: Option<String>,
    /// A request of this page that failed.
    page_error: Option<String>,
    sending: bool,
}

enum ChatAction {
    Capabilities(ChatCapabilities),
    Sessions(Vec<ChatSession>),
    Open(Option<Uuid>),
    Messages {
        session_id: Uuid,
        update: ChatMessages,
    },
    Sending(bool),
    Failed(String),
    ClearError,
}

impl ChatState {
    fn last_seq(&self) -> i32 {
        self.messages.last().map_or(0, |message| message.seq)
    }

    fn running(&self) -> bool {
        self.session_id.is_some() && self.status == ChatSessionStatus::Running
    }
}

impl Reducible for ChatState {
    type Action = ChatAction;

    fn reduce(self: Rc<Self>, action: Self::Action) -> Rc<Self> {
        let mut state = (*self).clone();
        match action {
            ChatAction::Capabilities(capabilities) => state.capabilities = Some(capabilities),
            ChatAction::Sessions(sessions) => state.sessions = sessions,
            ChatAction::Open(session_id) => {
                if state.session_id != session_id {
                    state.session_id = session_id;
                    state.messages.clear();
                    state.status = ChatSessionStatus::Idle;
                    state.turn_error = None;
                }
            }
            // An answer for a session that is not open any more is dropped.
            ChatAction::Messages { session_id, update } => {
                if state.session_id == Some(session_id) {
                    let last_seq = state.last_seq();
                    state
                        .messages
                        .extend(update.messages.into_iter().filter(|m| m.seq > last_seq));
                    state.status = update.status;
                    state.turn_error = update.error;
                }
            }
            ChatAction::Sending(sending) => state.sending = sending,
            ChatAction::Failed(error) => {
                state.page_error = Some(error);
                state.sending = false;
            }
            ChatAction::ClearError => state.page_error = None,
        }
        Rc::new(state)
    }
}

#[derive(Properties, PartialEq)]
pub struct ChatPageProps {
    pub user_session: UserSession,
    pub session_id: Option<Uuid>,
    pub on_navigate: Callback<AppRoute>,
}

fn load_sessions(state: UseReducerHandle<ChatState>, token: String) {
    spawn_local(async move {
        match chat_api::list_sessions(&token).await {
            Ok(sessions) => state.dispatch(ChatAction::Sessions(sessions)),
            Err(error) => state.dispatch(ChatAction::Failed(error)),
        }
    });
}

/// Reads the messages after `after`. A turn that is not running any more
/// can have a new title or a new position in the session list, so the list
/// is read again.
async fn load_messages(
    state: UseReducerHandle<ChatState>,
    token: String,
    session_id: Uuid,
    after: i32,
) {
    match chat_api::list_messages(&token, session_id, after).await {
        Ok(update) => {
            let running = update.status == ChatSessionStatus::Running;
            state.dispatch(ChatAction::Messages { session_id, update });
            if !running {
                load_sessions(state, token);
            }
        }
        Err(error) => state.dispatch(ChatAction::Failed(error)),
    }
}

#[function_component(ChatPage)]
pub fn chat_page(props: &ChatPageProps) -> Html {
    let state = use_reducer(ChatState::default);
    let input = use_state(String::new);
    let poll_in_flight = use_mut_ref(|| false);
    let thread_end = use_node_ref();
    let token = props.user_session.token.clone();

    {
        let state = state.clone();
        let token = token.clone();
        use_effect_with((), move |_| {
            load_sessions(state.clone(), token.clone());
            spawn_local(async move {
                match chat_api::capabilities(&token).await {
                    Ok(capabilities) => state.dispatch(ChatAction::Capabilities(capabilities)),
                    Err(error) => state.dispatch(ChatAction::Failed(error)),
                }
            });
        });
    }

    {
        let state = state.clone();
        let token = token.clone();
        use_effect_with(props.session_id, move |session_id| {
            state.dispatch(ChatAction::Open(*session_id));
            if let Some(session_id) = *session_id {
                spawn_local(load_messages(state, token, session_id, 0));
            }
        });
    }

    {
        let state = state.clone();
        let token = token.clone();
        let poll_in_flight = poll_in_flight.clone();
        let millis = if state.running() { POLL_INTERVAL_MS } else { 0 };
        use_interval(
            move || {
                let Some(session_id) = state.session_id else {
                    return;
                };
                if poll_in_flight.replace(true) {
                    return;
                }
                let state = state.clone();
                let token = token.clone();
                let poll_in_flight = poll_in_flight.clone();
                spawn_local(async move {
                    let after = state.last_seq();
                    load_messages(state, token, session_id, after).await;
                    poll_in_flight.replace(false);
                });
            },
            millis,
        );
    }

    {
        let thread_end = thread_end.clone();
        use_effect_with((state.messages.len(), state.running()), move |_| {
            if let Some(element) = thread_end.cast::<Element>() {
                element.scroll_into_view();
            }
        });
    }

    let enabled = state.capabilities.as_ref().is_none_or(|c| c.enabled);
    let can_send = enabled && !state.sending && !state.running() && !input.trim().is_empty();

    let submit = {
        let state = state.clone();
        let input = input.clone();
        let token = token.clone();
        let on_navigate = props.on_navigate.clone();
        Callback::from(move |_: ()| {
            let content = input.trim().to_string();
            if content.is_empty() || state.sending || state.running() {
                return;
            }
            let state = state.clone();
            let input = input.clone();
            let token = token.clone();
            let on_navigate = on_navigate.clone();
            state.dispatch(ChatAction::Sending(true));
            spawn_local(async move {
                let open_session = state.session_id;
                let session_id = match open_session {
                    Some(session_id) => session_id,
                    None => match chat_api::create_session(&token).await {
                        Ok(session) => session.session_id,
                        Err(error) => return state.dispatch(ChatAction::Failed(error)),
                    },
                };
                if let Err(error) = chat_api::post_message(&token, session_id, content).await {
                    return state.dispatch(ChatAction::Failed(error));
                }
                input.set(String::new());
                state.dispatch(ChatAction::Sending(false));
                if open_session.is_some() {
                    let after = state.last_seq();
                    load_messages(state, token, session_id, after).await;
                } else {
                    // The page reads the messages when the route opens the
                    // new session.
                    on_navigate.emit(AppRoute::Chat {
                        session_id: Some(session_id),
                    });
                }
            });
        })
    };

    let oninput = {
        let input = input.clone();
        Callback::from(move |event: InputEvent| {
            input.set(event.target_unchecked_into::<HtmlTextAreaElement>().value());
        })
    };
    let onkeydown = {
        let submit = submit.clone();
        Callback::from(move |event: KeyboardEvent| {
            if event.key() == "Enter" && !event.shift_key() {
                event.prevent_default();
                submit.emit(());
            }
        })
    };
    let onsubmit = {
        let submit = submit.clone();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            submit.emit(());
        })
    };

    // A link to a page of this app opens through the router.
    let on_thread_click = {
        let on_navigate = props.on_navigate.clone();
        Callback::from(move |event: MouseEvent| {
            let anchor = event
                .target()
                .and_then(|target| target.dyn_into::<Element>().ok())
                .and_then(|element| element.closest("a").ok().flatten());
            let Some(href) = anchor.and_then(|anchor| anchor.get_attribute("href")) else {
                return;
            };
            let inside_app = href.starts_with('/') && !href.starts_with("//");
            if inside_app && router::should_handle_spa_navigation(&event) {
                event.prevent_default();
                on_navigate.emit(router::parse_href(&href));
            }
        })
    };

    let on_new_chat = {
        let on_navigate = props.on_navigate.clone();
        Callback::from(move |_: MouseEvent| {
            on_navigate.emit(AppRoute::Chat { session_id: None });
        })
    };
    let on_clear_error = {
        let state = state.clone();
        Callback::from(move |_: MouseEvent| state.dispatch(ChatAction::ClearError))
    };

    let session_items = state.sessions.iter().map(|session| {
        let session_id = session.session_id;
        let route = AppRoute::Chat {
            session_id: Some(session_id),
        };
        let active = state.session_id == Some(session_id);
        let on_open = {
            let on_navigate = props.on_navigate.clone();
            let route = route.clone();
            Callback::from(move |event: MouseEvent| {
                if router::should_handle_spa_navigation(&event) {
                    event.prevent_default();
                    on_navigate.emit(route.clone());
                }
            })
        };
        let on_delete = {
            let state = state.clone();
            let token = token.clone();
            let on_navigate = props.on_navigate.clone();
            Callback::from(move |_: MouseEvent| {
                let state = state.clone();
                let token = token.clone();
                let on_navigate = on_navigate.clone();
                spawn_local(async move {
                    if let Err(error) = chat_api::delete_session(&token, session_id).await {
                        return state.dispatch(ChatAction::Failed(error));
                    }
                    if state.session_id == Some(session_id) {
                        on_navigate.emit(AppRoute::Chat { session_id: None });
                    }
                    load_sessions(state, token);
                });
            })
        };
        let title = if session.title.is_empty() {
            "New chat".to_string()
        } else {
            session.title.clone()
        };
        html! {
            <li key={session_id.to_string()}
                class={classes!("list-group-item", "d-flex", "align-items-center", "gap-2", active.then_some("active"))}>
                <a href={router::href(&route)} onclick={on_open}
                   class="flex-grow-1 text-truncate text-reset text-decoration-none" title={title.clone()}>
                    {title}
                </a>
                <button type="button" class="btn-close btn-sm" aria-label="Delete chat" onclick={on_delete} />
            </li>
        }
    });

    let results: HashMap<&str, &str> = state
        .messages
        .iter()
        .filter(|message| message.role == ChatRole::Tool)
        .filter_map(|message| {
            Some((
                message.tool_call_id.as_deref()?,
                message.content.as_deref()?,
            ))
        })
        .collect();
    let thread = state
        .messages
        .iter()
        .filter(|message| message.role != ChatRole::Tool)
        .map(|message| render_message(message, &results));

    html! {
        <div class="row">
            <div class="col-12 col-md-3 mb-3 mb-md-0">
                <button type="button" class="btn btn-outline-primary w-100 mb-3" onclick={on_new_chat}>
                    {"New chat"}
                </button>
                <ul class="list-group bh-chat-sessions overflow-auto">
                    {for session_items}
                </ul>
            </div>
            <div class="col-12 col-md-9 d-flex flex-column">
                if !enabled {
                    <div class="alert alert-warning" role="alert">
                        {"Chat is not available: the server has no LLM provider."}
                    </div>
                }
                if let Some(error) = &state.page_error {
                    <div class="alert alert-danger alert-dismissible" role="alert">
                        {error}
                        <button type="button" class="btn-close" onclick={on_clear_error}></button>
                    </div>
                }
                <div class="bh-chat-thread overflow-auto mb-3" onclick={on_thread_click}>
                    if state.session_id.is_none() {
                        <p class="text-body-secondary">
                            {"Ask a question about your bookmarks. The assistant searches and reads them, and names its sources."}
                        </p>
                    }
                    {for thread}
                    if state.running() {
                        <div class="d-flex align-items-center gap-2 text-body-secondary mb-3">
                            <div class="spinner-border spinner-border-sm" role="status"></div>
                            <span>{"Working…"}</span>
                        </div>
                    }
                    if let Some(error) = &state.turn_error {
                        <div class="alert alert-danger" role="alert">
                            {format!("The turn failed: {error}")}
                        </div>
                    }
                    <div ref={thread_end}></div>
                </div>
                <form class="d-flex gap-2" {onsubmit}>
                    <textarea class="form-control" rows="2" placeholder="Ask about your bookmarks"
                        value={(*input).clone()} {oninput} {onkeydown} disabled={!enabled} />
                    <button type="submit" class="btn btn-primary align-self-end" disabled={!can_send}>
                        {"Send"}
                    </button>
                </form>
            </div>
        </div>
    }
}

fn render_message(message: &ChatMessage, results: &HashMap<&str, &str>) -> Html {
    let content = message.content.clone().unwrap_or_default();
    let key = message.seq.to_string();
    match message.role {
        ChatRole::User => html! {
            <div {key} class="d-flex justify-content-end mb-3">
                <div class="card bg-body-secondary bh-chat-user">
                    <div class="card-body py-2 bh-chat-user-text">{content}</div>
                </div>
            </div>
        },
        _ => html! {
            <div {key} class="mb-3">
                if !content.trim().is_empty() {
                    <MarkdownRender content={content} />
                }
                {for message.tool_calls.iter().flatten().map(|call| render_tool_call(call, results))}
            </div>
        },
    }
}

/// One collapsed row for a tool call. The open row shows the arguments and
/// the result.
fn render_tool_call(call: &ChatToolCall, results: &HashMap<&str, &str>) -> Html {
    let arguments = serde_json::to_string_pretty(&call.arguments)
        .unwrap_or_else(|_| call.arguments.to_string());
    let brief = call
        .arguments
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, value)| !value.is_null())
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join(", ");
    html! {
        <details key={call.id.clone()} class="small text-body-secondary mb-1">
            <summary>
                <code>{&call.name}</code>
                {" "}
                <span class="text-truncate">{brief}</span>
            </summary>
            <pre class="bh-chat-tool mt-1 mb-1 p-2 bg-body-tertiary rounded">{arguments}</pre>
            {
                match results.get(call.id.as_str()) {
                    Some(result) => html! {
                        <pre class="bh-chat-tool mb-2 p-2 bg-body-tertiary rounded">{*result}</pre>
                    },
                    None => html! { <p class="mb-2">{"No result yet."}</p> },
                }
            }
        </details>
    }
}
