//! What becomes of what an agent another one started asks the user: nobody may
//! be there to answer it.
//!
//! - One nobody answers within [`ANSWER_WITHIN`] of its card showing is refused,
//!   this once, and the agent goes on with its turn. Someone looking at the
//!   conversation changes nothing.
//! - Where the user lets the agent that started it do everything, and it has no
//!   modes to follow that with, Codeg allows each tool call it asks about, this
//!   once. A plan, a question, a form or a link is still the user's.
//!
//! `driver::shell::unanswered` does this on a hosted connection; on an ACP one
//! `acp::connection` does for permissions, and the manager for questions and
//! plans.

use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use codeg_protocol::agent::{
    ApprovalSubject, IntentAction, IntentScope, Item, ItemBody, OptionIntent, Request,
    RequestPayload,
};
use futures::future::BoxFuture;
use futures::FutureExt;
use serde_json::Value;
use tokio::sync::RwLock;
use tokio::time::Instant;

use crate::acp::connection::GATED_CALL_WAIT;
use crate::acp::ext_permission::{installed_bridge, under_explicit_policy};
use crate::acp::question::is_antigravity_interaction_id;
use crate::acp::question::PI_EXTENSION_UI_ID_PREFIX;
use crate::acp::session_state::{extract_tool_call_id, SessionState, ToolCallStatus, ToolKind};
use crate::acp::types::{PermissionOptionInfo, PlanPermission};

/// How long a card waits for its answer.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(10 * 60);

/// What the agent is told with a refusal, where its protocol carries words.
pub(crate) const REFUSED: &str = "Nobody was there to answer this in time, so it was refused. \
     Go on in a way that doesn't need it; if there is none, say in your report what is left \
     undone.";

/// Most of a request in the report, in characters.
const WORDS_CHARS: usize = 300;

type Note = Box<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// Goes with every connection of an agent that another one started
/// (`SessionState::stand_in`).
pub struct StandIn {
    allows_tools: AtomicBool,
    own_mode: AtomicBool,
    note: Note,
}

impl StandIn {
    /// `note` puts a refused request in the agent's report.
    pub fn new<F>(note: impl Fn(String) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        Self {
            allows_tools: AtomicBool::new(false),
            own_mode: AtomicBool::new(false),
            note: Box::new(move |what| note(what).boxed()),
        }
    }

    /// Whether to allow tool calls from here on: looked up before each turn, as
    /// the mode of an agent that has one is.
    pub fn allow_tools(&self, allow: bool) {
        self.allows_tools.store(allow, Ordering::Release);
    }

    pub fn allows_tools(&self) -> bool {
        self.allows_tools.load(Ordering::Acquire)
    }

    /// Whether the agent works in the mode it starts with by itself, which it
    /// keeps while its parent's asks for everything. Not known of a session that
    /// was opened again: its mode may be one it took after its parent.
    pub(crate) fn has_own_mode(&self) -> bool {
        self.own_mode.load(Ordering::Acquire)
    }

    pub(crate) fn set_own_mode(&self, own: bool) {
        self.own_mode.store(own, Ordering::Release);
    }

    /// `what` is refused. To be told before the agent hears of it, whose turn
    /// may end on that.
    pub(crate) async fn refused(&self, what: String) {
        (self.note)(what).await;
    }
}

impl fmt::Debug for StandIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StandIn")
            .field("allows_tools", &self.allows_tools())
            .finish_non_exhaustive()
    }
}

/// Whether the session's tool calls are allowed in the user's place. Never
/// where someone else answers for the session (a `codeg-cli` run's policy).
async fn allows_tools(state: &RwLock<SessionState>) -> bool {
    let state = state.read().await;
    let stand_in = state.stand_in.as_ref();
    stand_in.is_some_and(|stand_in| stand_in.allows_tools()) && !governed(&state)
}

/// Whether an explicit policy answers for the session.
pub(crate) fn governed(state: &SessionState) -> bool {
    under_explicit_policy(
        installed_bridge(),
        &state.connection_id,
        &state.owner_window_label,
        state.cli_run.is_some(),
    )
}

/// The option that allows `request` in the user's place, when no extension has
/// a word to say; `None`: they are asked.
pub(crate) async fn allowance(state: &RwLock<SessionState>, request: &Request) -> Option<String> {
    let option_id = once(request)?;
    allows_tools(state).await.then(|| option_id.to_owned())
}

/// The one option that allows the tool call `request` is about, this once.
pub(crate) fn once(request: &Request) -> Option<&str> {
    let RequestPayload::Approval {
        subject: ApprovalSubject::Tool,
        options,
        ..
    } = &request.payload
    else {
        return None;
    };
    let once = Some(OptionIntent {
        action: IntentAction::Allow,
        scope: IntentScope::Once,
    });
    let option = only(options.iter().filter(|option| option.intent == once))?;
    Some(&option.option_id)
}

/// [`allowance`] for the permission request of an ACP agent. Some of them ask
/// their questions that way too, so it has to be plain that it is about a tool:
/// it says what kind of work it is, or names a call the agent told of.
pub(crate) async fn acp_allowance(
    state: &RwLock<SessionState>,
    tool_call: &Value,
    options: &[PermissionOptionInfo],
) -> Option<String> {
    let id = extract_tool_call_id(tool_call);
    let asks_else = PlanPermission::of(tool_call, options).is_some()
        || text(tool_call, "kind") == Some("switch_mode")
        || id.starts_with(PI_EXTENSION_UI_ID_PREFIX)
        || is_antigravity_interaction_id(&id);
    if id.is_empty() || asks_else {
        return None;
    }
    let option = only(options.iter().filter(|option| option.kind == "allow_once"))?;
    if !allows_tools(state).await {
        return None;
    }
    let works = matches!(
        text(tool_call, "kind"),
        Some("read" | "edit" | "delete" | "move" | "search" | "execute" | "fetch")
    );
    let gates_a_tool = works || told_of(state, &id).await;
    gates_a_tool.then(|| option.option_id.clone())
}

/// Whether the agent told of the call `id`, which hasn't ended. It does so
/// before it asks, but its frames are read on another task: waited for as
/// `connection::permissions::try_auto_allow_codeg_unasked` does.
async fn told_of(state: &RwLock<SessionState>, id: &str) -> bool {
    let deadline = Instant::now() + GATED_CALL_WAIT;
    loop {
        if let Some(call) = state.read().await.active_tool_calls.get(id) {
            let waits = matches!(
                call.status,
                ToolCallStatus::Pending | ToolCallStatus::InProgress
            );
            return waits && call.kind != ToolKind::Think;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The only one there is.
fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

/// `request`, which is about `item`, in a line of the report.
pub(crate) fn in_words(request: &Request, item: Option<&Item>) -> String {
    match &request.payload {
        RequestPayload::Approval {
            subject: ApprovalSubject::Plan,
            ..
        } => PLAN.to_owned(),
        RequestPayload::Approval { title, .. } => {
            let call = item.and_then(|item| match &item.body {
                ItemBody::ToolCall(call) => Some(call),
                _ => None,
            });
            let own = call.map(|call| call.title.as_deref().unwrap_or(&call.name));
            let title = Some(title.as_str()).filter(|title| !title.trim().is_empty());
            let changed = call.and_then(|call| call.changes.first());
            words(
                title.or(own).unwrap_or(TOOL_CALL),
                call.and_then(|call| call.input.as_ref()),
                changed.map(|change| change.path.as_str()),
            )
        }
        RequestPayload::Question { questions } => {
            question_in_words(questions.first().map(|q| q.question.as_str()))
        }
        RequestPayload::Form { message, .. } => question_in_words(Some(message)),
        RequestPayload::Url { url, .. } => line(&format!("Open {url}")),
        _ => TOOL_CALL.to_owned(),
    }
}

/// The permission request of an ACP agent, in a line of the report.
pub(crate) fn acp_in_words(tool_call: &Value) -> String {
    let meta = tool_call.get("_meta");
    let named = |by: &str| text(meta?.get(by)?, "title");
    let title = named("claudeCode")
        .or_else(|| named("permission"))
        .or_else(|| text(tool_call, "title"));
    let input = tool_call
        .get("rawInput")
        .or_else(|| tool_call.get("raw_input"));
    words(title.unwrap_or(TOOL_CALL), input, None)
}

pub(crate) const PLAN: &str = "Going ahead with its plan";
const TOOL_CALL: &str = "A tool call";

pub(crate) fn question_in_words(question: Option<&str>) -> String {
    line(&format!("Its question: {}", question.unwrap_or_default()))
}

/// A tool call by its title, and what it is about where that doesn't say it.
fn words(title: &str, input: Option<&Value>, path: Option<&str>) -> String {
    let named = ["command", "file_path", "path", "url"];
    let about = named
        .iter()
        .find_map(|key| text(input?, key))
        .or(path)
        .filter(|about| !title.contains(about));
    match about {
        Some(about) => line(&format!("{title}: {about}")),
        None => line(title),
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let text = value.get(key)?.as_str()?;
    (!text.trim().is_empty()).then_some(text)
}

/// `text` on one line, not too long a one.
fn line(text: &str) -> String {
    let whole = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match whole.char_indices().nth(WORDS_CHARS) {
        Some((end, _)) => format!("{}…", &whole[..end]),
        None => whole,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_protocol::acp::question::QuestionSpec;
    use codeg_protocol::agent::{ApprovalOption, RequestId, ResponseRoute};
    use serde_json::json;

    use super::*;
    use crate::acp::types::AcpEvent;
    use crate::models::agent::AgentType;

    fn session(allows: Option<bool>) -> RwLock<SessionState> {
        let mut state = SessionState::new(
            "conn".to_owned(),
            AgentType::Pi,
            None,
            "background".to_owned(),
            None,
        );
        state.stand_in = allows.map(|allows| {
            let stand_in = StandIn::new(|_| async {});
            stand_in.allow_tools(allows);
            Arc::new(stand_in)
        });
        RwLock::new(state)
    }

    fn request(payload: RequestPayload) -> Request {
        Request {
            request_id: RequestId::new("r1"),
            turn_id: None,
            item_id: None,
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload,
        }
    }

    fn approval(subject: ApprovalSubject, scopes: &[IntentScope]) -> Request {
        let options = scopes.iter().enumerate().map(|(at, scope)| ApprovalOption {
            option_id: format!("allow-{at}"),
            label: "Yes".to_owned(),
            description: None,
            intent: Some(OptionIntent {
                action: IntentAction::Allow,
                scope: *scope,
            }),
            target_mode: None,
            subject: None,
        });
        request(RequestPayload::Approval {
            subject,
            title: "Run a command".to_owned(),
            detail: None,
            path: None,
            entries: Vec::new(),
            options: options.collect(),
        })
    }

    #[tokio::test]
    async fn a_tool_call_is_allowed_once_and_nothing_else_is() {
        use ApprovalSubject::{Hooks, McpServers, Plan, Tool, Unknown, WorkspaceTrust};
        let state = session(Some(true));
        let tool = approval(Tool, &[IntentScope::Always, IntentScope::Once]);
        assert_eq!(allowance(&state, &tool).await.as_deref(), Some("allow-1"));
        // No option for this once, or two of them: which it is isn't plain.
        for scopes in [
            &[IntentScope::Turn, IntentScope::Session][..],
            &[IntentScope::Once, IntentScope::Once][..],
        ] {
            assert_eq!(allowance(&state, &approval(Tool, scopes)).await, None);
        }
        for subject in [Plan, WorkspaceTrust, Hooks, McpServers, Unknown] {
            let asked = approval(subject, &[IntentScope::Once]);
            assert_eq!(allowance(&state, &asked).await, None, "{subject:?}");
        }
        let link = request(RequestPayload::Url {
            server: None,
            message: "Sign in".to_owned(),
            url: "https://example.com".to_owned(),
        });
        assert_eq!(allowance(&state, &link).await, None);
    }

    #[tokio::test]
    async fn only_where_the_parents_agent_may_do_everything() {
        let tool = approval(ApprovalSubject::Tool, &[IntentScope::Once]);
        assert_eq!(allowance(&session(None), &tool).await, None);
        assert_eq!(allowance(&session(Some(false)), &tool).await, None);
        // The policy of a headless run answers all that is asked in it.
        let run = session(Some(true));
        run.write().await.cli_run = Some(crate::cli_run::CliRunTag {
            run_id: "run-1".to_owned(),
            policy: crate::cli_run::PermissionPolicy::Wait,
            depth: 0,
        });
        assert_eq!(allowance(&run, &tool).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_acp_agents_plans_and_questions_are_asked() {
        let state = session(Some(true));
        let option = |id: &str, kind: &str| PermissionOptionInfo {
            option_id: id.to_owned(),
            name: id.to_owned(),
            kind: kind.to_owned(),
            meta: None,
        };
        let options = vec![option("yes", "allow_once"), option("no", "reject_once")];
        let call = json!({ "toolCallId": "call-1", "title": "Run ls", "kind": "execute" });
        let allowed = acp_allowance(&state, &call, &options).await;
        assert_eq!(allowed.as_deref(), Some("yes"));
        for asked in [
            json!({ "toolCallId": "call-1", "subject": "plan" }),
            json!({ "toolCallId": "call-1", "kind": "switch_mode" }),
            json!({ "toolCallId": "interaction_396e46cc", "title": "Which one?" }),
            json!({ "toolCallId": "pi-ui-1", "title": "Sure?" }),
            json!({ "title": "Something" }),
            // MiniMax Code's questions.
            json!({ "toolCallId": "perm_1", "title": "ask" }),
        ] {
            assert_eq!(
                acp_allowance(&state, &asked, &options).await,
                None,
                "{asked}"
            );
        }
        let choices = vec![option("a", "allow_once"), option("b", "allow_once")];
        assert_eq!(acp_allowance(&state, &call, &choices).await, None);
        let always = vec![option("yes", "allow_always")];
        assert_eq!(acp_allowance(&state, &call, &always).await, None);
    }

    /// An MCP tool's call says no kind of work, but the agent told of it.
    #[tokio::test(start_paused = true)]
    async fn a_call_the_agent_told_of_is_allowed_while_it_waits() {
        let state = session(Some(true));
        let tells = |status: &str| AcpEvent::ToolCall {
            tool_call_id: "call-1".to_owned(),
            title: "docs: search".to_owned(),
            kind: "other".to_owned(),
            status: status.to_owned(),
            content: None,
            raw_input: None,
            raw_output: None,
            locations: None,
            meta: None,
            images: None,
        };
        let options = vec![PermissionOptionInfo {
            option_id: "yes".to_owned(),
            name: "Yes".to_owned(),
            kind: "allow_once".to_owned(),
            meta: None,
        }];
        let asked = json!({ "toolCallId": "call-1", "title": "docs: search" });
        assert_eq!(acp_allowance(&state, &asked, &options).await, None);
        state.write().await.apply_event(&tells("pending"));
        let allowed = acp_allowance(&state, &asked, &options).await;
        assert_eq!(allowed.as_deref(), Some("yes"));
        state.write().await.apply_event(&tells("completed"));
        assert_eq!(acp_allowance(&state, &asked, &options).await, None);
    }

    #[test]
    fn the_report_says_what_was_refused() {
        let run = json!({ "title": "Run command", "rawInput": { "command": "rm -rf\n build" } });
        assert_eq!(acp_in_words(&run), "Run command: rm -rf build");
        let said = json!({ "title": "rm build", "rawInput": { "command": "rm build" } });
        assert_eq!(acp_in_words(&said), "rm build");
        assert_eq!(acp_in_words(&json!({})), "A tool call");

        let asked = request(RequestPayload::Question {
            questions: vec![QuestionSpec {
                id: "q".to_owned(),
                question: "Which one?".to_owned(),
                header: "Pick".to_owned(),
                multi_select: false,
                options: Vec::new(),
                is_secret: false,
                allow_other: true,
            }],
        });
        assert_eq!(in_words(&asked, None), "Its question: Which one?");
        assert_eq!(in_words(&approval(ApprovalSubject::Plan, &[]), None), PLAN);
        assert_eq!(line(&"x".repeat(400)).chars().count(), WORDS_CHARS + 1);
    }
}
