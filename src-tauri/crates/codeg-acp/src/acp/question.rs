//! Interactive multiple-choice question ("ask the user") domain types.
//!
//! Mid-turn an agent can ask the user one or more multiple-choice questions and
//! wait for the answer. They render as an interactive card above the
//! conversation input box. There are two kinds:
//!   * its own (a native ask tool, a form it sends): in memory, parked until
//!     the user answers, gone with the turn or the connection;
//!   * asked with the `ask_user_question` MCP tool of `codeg-mcp`: kept in the
//!     database until the user settles it, however long the tool call may wait
//!     ([`crate::acp::kept_questions`]).
//!
//! This module holds the pieces shared across layers so the manager, the
//! delegation listener, the MCP companion plumbing, and the settings command
//! don't each grow their own copy:
//!   * [`QuestionSpec`] / [`QuestionOption`] — one question + its choices.
//!   * [`PendingQuestionState`] — the awaiting-answer set stored on the session.
//!   * [`QuestionAnswer`] / [`QuestionAnswerItem`] — the user's submission
//!     (frontend → backend).
//!   * [`QuestionOutcome`] / [`QuestionAnsweredItem`] — the self-describing
//!     result handed back to the blocked tool (so the companion can render it
//!     without re-holding the questions).
//!   * [`SessionQuestionAccess`] — the trait the production `ConnectionManager`
//!     implements for the listener and the connections (kept here so both can be
//!     unit tested with an in-memory stub, mirroring `SessionFeedbackAccess`).
//!   * [`QuestionRuntimeConfig`] — the hot-swappable "is the feature on?" flag,
//!     read at MCP injection time (mirrors [`crate::acp::feedback`]).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::acp::delegation::transport::AskAnswer;
use agent_client_protocol::schema::v1::{
    CreateElicitationRequest, CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction,
    ElicitationContentValue, ElicitationMode, ElicitationPropertySchema, ElicitationScope,
    MultiSelectItems, StringPropertySchema,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio::sync::{oneshot, RwLock};

pub use codeg_protocol::acp::question::*;

/// Upper bounds on any set the card shows ([`validate_specs`]). Above the
/// [`MAX_QUESTIONS`] / [`MAX_OPTIONS`] the `ask_user_question` tool advertises,
/// because `agy acp` advertises no limit to its model: cutting its form at four
/// would hide choices from the user and report an unseen question to the model
/// as "User Skipped".
pub const MAX_FORM_QUESTIONS: usize = 10;
pub const MAX_FORM_OPTIONS: usize = 20;

/// The pending (awaiting-answer) question set stored on
/// `SessionState.pending_question`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingQuestionState {
    pub question_id: String,
    pub questions: Vec<QuestionSpec>,
    pub created_at: DateTime<Utc>,
}

/// One question's answer (frontend → backend). `labels` carries the selected
/// option labels (and any free-text "Other" the user typed, which the host UI
/// always offers); single-select submits exactly one label. camelCase on the
/// wire — this is constructed by the frontend, not read from an event payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswerItem {
    pub question_id: String,
    pub labels: Vec<String>,
}

/// The user's full submission for a pending question set (frontend → backend →
/// the blocked tool). `declined` is set when the user dismissed the card
/// without choosing — the agent then proceeds with its own judgment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    #[serde(default)]
    pub answers: Vec<QuestionAnswerItem>,
    #[serde(default)]
    pub declined: bool,
}

/// One answered question, joined with its prompt text so the result is
/// self-describing (the companion renders it without holding the questions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnsweredItem {
    pub question: String,
    pub header: String,
    pub multi_select: bool,
    /// The labels the user chose (or typed via "Other").
    pub selected: Vec<String>,
}

/// The resolved outcome delivered over the broker socket to the blocked tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOutcome {
    #[serde(default)]
    pub answers: Vec<QuestionAnsweredItem>,
    #[serde(default)]
    pub declined: bool,
}

/// What [`SessionQuestionAccess::register_question`] hands back to the listener:
/// the new question id plus the receiver to await the user's answer on.
pub struct RegisteredQuestion {
    pub question_id: String,
    pub answer_rx: oneshot::Receiver<QuestionOutcome>,
}

/// Listener-facing access to register / cancel a pending question on a parent
/// connection. The production impl (`ConnectionManagerQuestionLookup`) wraps the
/// `ConnectionManager`; tests use an in-memory stub. Mirrors
/// [`crate::acp::feedback::SessionFeedbackAccess`] and
/// `crate::acp::delegation::listener::ParentSessionLookup`.
#[async_trait]
pub trait SessionQuestionAccess: Send + Sync {
    /// Register a question set the agent of the connection asks by itself,
    /// broadcast it to every attached client, and return a
    /// receiver that resolves when the user answers (or the question is
    /// canceled). `None` when the connection is gone — nothing to ask.
    async fn register_question(
        &self,
        parent_connection_id: &str,
        questions: Vec<QuestionSpec>,
    ) -> Option<RegisteredQuestion>;

    /// Ask the user for an agent's `ask_user_question` call, and wait: until they
    /// answer, for `within` at most, or until `gone` says that nobody waits any
    /// more. The question is kept (`pending_question_service`) and outlives the
    /// call; an answer that comes later goes to the agent as a message
    /// (`acp::collab`).
    ///
    /// The default asks nobody, for stubs.
    async fn ask(
        &self,
        _parent_connection_id: &str,
        _questions: Vec<QuestionSpec>,
        _for_input: Option<String>,
        _within: Option<std::time::Duration>,
        _gone: tokio_util::sync::CancellationToken,
    ) -> AskAnswer {
        AskAnswer::Waiting
    }

    /// Stop the connection's running turn the way the user's Stop does
    /// (`ConnectionManager::cancel`: the agent's `session/cancel` and the
    /// conversation row's `Cancelled`), for an agent that waits for the turn to
    /// be cancelled once its question is declined (antigravity-acp 1.5.2).
    ///
    /// The default does nothing, for stubs.
    async fn cancel_turn(&self, _connection_id: &str) {}

    /// Whether question `question_id` was declined for the user, who didn't answer
    /// it in time (`collab::stand_in`).
    ///
    /// The default says no, for stubs.
    async fn went_unanswered(&self, _question_id: &str) -> bool {
        false
    }

    /// Cancel a pending question of the agent's own: it took it back, or the
    /// connection is tearing down. Removes it and clears the card on every
    /// client. No-op if it was already answered / gone.
    async fn cancel_question(&self, parent_connection_id: &str, question_id: &str);

    /// Cancel every pending question of the agent's own on a connection whose
    /// turn is over or that is tearing down, so its entry — and the handler
    /// parked on it — is reclaimed synchronously. Those asked with
    /// [`Self::ask`] stay. No-op when the connection has no pending ask.
    async fn cancel_questions_by_parent(&self, parent_connection_id: &str);
}

/// Bound the count + size of already-typed specs, as [`parse_questions`] does a
/// tool call's (with the wider [`MAX_FORM_QUESTIONS`] / [`MAX_FORM_OPTIONS`]).
/// The companion validates before sending, but the broker socket is only
/// token-gated, so a hand-rolled client could bypass that path and ride
/// oversized or malformed specs straight into the broadcast `QuestionRequest`
/// event and the `pending_question` snapshot. The listener registers through
/// this, declining the ask on `Err` rather than trusting unbounded input — the
/// authoritative answer-side bounds already live in [`build_outcome`], so this
/// closes the matching gap on the request side.
pub fn validate_specs(specs: &[QuestionSpec]) -> Result<(), String> {
    if specs.is_empty() || specs.len() > MAX_FORM_QUESTIONS {
        return Err(format!(
            "expected 1..={MAX_FORM_QUESTIONS} questions, got {}",
            specs.len()
        ));
    }
    let mut seen_ids = std::collections::HashSet::new();
    for (qi, q) in specs.iter().enumerate() {
        // `parse_questions` mints a fresh uuid per question; a hand-rolled client
        // could send empty / colliding ids, and the answer routing + UI state map
        // key on `id`, so duplicates would misroute or collide.
        if q.id.trim().is_empty() {
            return Err(format!("questions[{qi}] has an empty `id`"));
        }
        if !seen_ids.insert(q.id.as_str()) {
            return Err(format!("questions[{qi}] has a duplicate `id` {:?}", q.id));
        }
        if q.question.trim().is_empty() {
            return Err(format!("questions[{qi}] has an empty `question`"));
        }
        if q.question.chars().count() > MAX_QUESTION_TEXT_CHARS {
            return Err(format!(
                "questions[{qi}] `question` exceeds {MAX_QUESTION_TEXT_CHARS} characters"
            ));
        }
        if q.header.trim().is_empty() {
            return Err(format!("questions[{qi}] has an empty `header`"));
        }
        if q.header.chars().count() > MAX_HEADER_CHARS {
            return Err(format!(
                "questions[{qi}] `header` exceeds {MAX_HEADER_CHARS} characters"
            ));
        }
        // Unlike `parse_questions` (the codeg-mcp tool contract, which keeps
        // its [`MIN_OPTIONS`] floor), typed specs allow 0..=[`MAX_FORM_OPTIONS`]:
        // a question with no options is a legal free-text ask — the card
        // renders its always-present "Other" input alone (codex elicitation
        // and MCP-server forms ask open questions this way).
        if q.options.len() > MAX_FORM_OPTIONS {
            return Err(format!(
                "questions[{qi}] must have at most {MAX_FORM_OPTIONS} options"
            ));
        }
        let mut seen_labels = std::collections::HashSet::new();
        for (oi, o) in q.options.iter().enumerate() {
            if o.label.trim().is_empty() {
                return Err(format!("questions[{qi}].options[{oi}] has an empty `label`"));
            }
            if o.label.chars().count() > MAX_QUESTION_TEXT_CHARS {
                return Err(format!(
                    "questions[{qi}].options[{oi}] `label` exceeds {MAX_QUESTION_TEXT_CHARS} characters"
                ));
            }
            // Mirror parse_questions: labels are the React key + selection identity
            // and answers are submitted by label, so duplicates (trimmed) are
            // ambiguous.
            if !seen_labels.insert(o.label.trim()) {
                return Err(format!(
                    "questions[{qi}] has a duplicate option label {:?}",
                    o.label
                ));
            }
            if o.description.chars().count() > MAX_QUESTION_TEXT_CHARS {
                return Err(format!(
                    "questions[{qi}].options[{oi}] `description` exceeds {MAX_QUESTION_TEXT_CHARS} characters"
                ));
            }
        }
    }
    Ok(())
}

/// Join the user's submission with the original questions into a self-describing
/// [`QuestionOutcome`], normalizing + validating against the stored specs. The
/// UI enforces these rules, but `acp_answer_question` is a plain API a stale or
/// hand-rolled client can hit directly, so the authoritative checks live here.
///
/// Iterates the TRUSTED `questions` (≤ [`MAX_FORM_QUESTIONS`]), not the client's
/// `answers`, so a flood of unknown / duplicate answer items can neither grow an
/// intermediate set nor bloat the output — extra items are simply never looked
/// up. For each spec question it takes the first matching answer (dedup) and:
///   * trims each label, drops empties, bounds each to [`MAX_QUESTION_TEXT_CHARS`];
///   * caps the count — single-select keeps 1, multi-select keeps at most every
///     real option plus one free-text "Other" (`options.len() + 1`);
///   * drops a question left with no usable label.
///
/// Output is therefore bounded by the question set's own size, in asked order.
/// A declined submission yields an empty, `declined: true` outcome.
/// What stands in for a secret answer anywhere but in the executor's own
/// tool result.
pub const REDACTED_SECRET: &str = "•••";

/// The outcome of `answer` as it may be kept and shown: the answers to a
/// question that asks for a secret (`is_secret`) read [`REDACTED_SECRET`].
pub fn redacted_outcome(questions: &[QuestionSpec], answer: &QuestionAnswer) -> QuestionOutcome {
    let mut shown = answer.clone();
    for item in &mut shown.answers {
        let secret = questions
            .iter()
            .any(|q| q.id == item.question_id && q.is_secret);
        if secret && !item.labels.is_empty() {
            item.labels = vec![REDACTED_SECRET.to_string()];
        }
    }
    build_outcome(questions, &shown)
}

pub fn build_outcome(questions: &[QuestionSpec], answer: &QuestionAnswer) -> QuestionOutcome {
    if answer.declined {
        return QuestionOutcome {
            answers: Vec::new(),
            declined: true,
        };
    }
    let answers = questions
        .iter()
        .filter_map(|spec| {
            let a = answer.answers.iter().find(|a| a.question_id == spec.id)?;
            // Cap selections to the question's own size: single-select → 1;
            // multi-select → every real option plus one "Other". Enforce the cap
            // DURING iteration (early break, allocate only kept labels) so a
            // pathological `labels` array can't do unbounded intermediate work.
            let cap = if spec.multi_select {
                spec.options.len() + 1
            } else {
                1
            };
            let mut labels: Vec<String> = Vec::with_capacity(cap);
            for l in &a.labels {
                if labels.len() == cap {
                    break;
                }
                let trimmed = l.trim();
                if trimmed.is_empty() {
                    continue;
                }
                labels.push(trimmed.chars().take(MAX_QUESTION_TEXT_CHARS).collect());
            }
            if labels.is_empty() {
                return None;
            }
            Some(QuestionAnsweredItem {
                question: spec.question.clone(),
                header: spec.header.clone(),
                multi_select: spec.multi_select,
                selected: labels,
            })
        })
        .collect();
    QuestionOutcome {
        answers,
        declined: false,
    }
}

/// Some native asks carry NO `header` (the short category chip codeg renders):
/// grok's `ask_user_question` tool and pi's extension-UI `select` both send bare
/// question text. Synthesize one from the leading characters, bounded to
/// [`MAX_HEADER_CHARS`]. Always returns a non-empty, in-bounds string so
/// [`validate_specs`] accepts it.
pub fn synthesize_header(question: &str) -> String {
    let header: String = question.trim().chars().take(MAX_HEADER_CHARS).collect();
    let header = header.trim();
    if header.is_empty() {
        "Ask".to_string()
    } else {
        header.to_string()
    }
}

/// Convert grok's native `_x.ai/ask_user_question` ext-request params into codeg
/// [`QuestionSpec`]s, so grok's own questions render in the SAME interactive card
/// as the `codeg-mcp` ask tool (grok emits an ACP ext request and blocks on the
/// reply; if codeg doesn't answer it, grok falls back to inert fire-and-forget
/// rendering — see the connection handler). Grok's wire shape per question is
/// `{question, options:[{label, description}], multiSelect}` — no `header`, which
/// we synthesize. Counts are clamped to codeg's bounds because
/// [`crate::acp::manager::ConnectionManager::register_question`] re-runs
/// [`validate_specs`] and would otherwise decline the whole ask: more than
/// [`MAX_QUESTIONS`] questions or [`MAX_OPTIONS`] options are truncated (logged,
/// never silently dropped), and duplicate option labels — which `validate_specs`
/// rejects as ambiguous — are deduped. A question left with fewer than
/// [`MIN_OPTIONS`] usable options is not a real choice and fails the request
/// (grok then falls back — no worse than before the bridge existed).
pub fn parse_grok_ext_questions(params: &Value) -> Result<Vec<QuestionSpec>, String> {
    let arr = params
        .get("questions")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "ask_user_question ext request missing `questions` array".to_string())?;
    if arr.is_empty() {
        return Err("ask_user_question ext request has no questions".to_string());
    }
    if arr.len() > MAX_QUESTIONS {
        tracing::warn!(target: "codeg_lib::acp::question", 
            "[grok ask] dropping {} question(s) past the max of {MAX_QUESTIONS}",
            arr.len() - MAX_QUESTIONS
        );
    }
    let mut out = Vec::with_capacity(arr.len().min(MAX_QUESTIONS));
    for (qi, q) in arr.iter().take(MAX_QUESTIONS).enumerate() {
        let question = q
            .get("question")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("questions[{qi}] is missing a non-empty `question`"))?;
        let multi_select = q
            .get("multiSelect")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let opts = q
            .get("options")
            .and_then(|v| v.as_array())
            .ok_or_else(|| format!("questions[{qi}] is missing an `options` array"))?;
        if opts.len() > MAX_OPTIONS {
            tracing::warn!(target: "codeg_lib::acp::question", 
                "[grok ask] questions[{qi}] has {} options; truncating to {MAX_OPTIONS}",
                opts.len()
            );
        }
        let mut options = Vec::with_capacity(opts.len().min(MAX_OPTIONS));
        let mut seen_labels = std::collections::HashSet::new();
        for o in opts {
            if options.len() == MAX_OPTIONS {
                break;
            }
            let label = o
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(label) = label else { continue };
            // `validate_specs` rejects duplicate labels (the label is the card's
            // React key + selection identity); dedup rather than fail the ask.
            if !seen_labels.insert(label.to_string()) {
                continue;
            }
            let description: String = o
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .chars()
                .take(MAX_QUESTION_TEXT_CHARS)
                .collect();
            options.push(QuestionOption {
                label: label.chars().take(MAX_QUESTION_TEXT_CHARS).collect(),
                description,
            });
        }
        if options.len() < MIN_OPTIONS {
            return Err(format!(
                "questions[{qi}] has fewer than {MIN_OPTIONS} usable options"
            ));
        }
        out.push(QuestionSpec {
            id: uuid::Uuid::new_v4().to_string(),
            question: question.chars().take(MAX_QUESTION_TEXT_CHARS).collect(),
            header: synthesize_header(question),
            multi_select,
            options,
            is_secret: false,
            allow_other: true,
        });
    }
    Ok(out)
}

/// pi-acp's tool-call id prefix for an extension-UI request
/// (`extensionUiToolCall`, pi-acp 0.0.33). It is the only marker that
/// distinguishes a `ctx.ui.*` dialog from a real tool approval, since both
/// arrive as a plain `session/request_permission`. Public so the connection
/// handler can screen requests on it before paying for anything else — one
/// definition, so the cheap screen and the full parse can never drift.
pub const PI_EXTENSION_UI_ID_PREFIX: &str = "pi-ui-";

/// pi-acp's option-id prefix for a `select` choice (`CHOICE_OPTION_PREFIX`); it
/// maps the id back to the index of its own options array when replying to the
/// extension.
const PI_CHOICE_OPTION_PREFIX: &str = "choice-";

/// pi's extension-UI `select` ask, lifted off a `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiSelectAsk {
    /// The single question to register on the interactive card.
    pub spec: QuestionSpec,
    /// `(option label, permission optionId)` in wire order. The user picks a
    /// LABEL on the card, but pi must be answered with the id that label arrived
    /// with — pi-acp turns it back into an index into its own options array — so
    /// the pairing has to survive the round trip.
    pub option_ids: Vec<(String, String)>,
}

/// Recognize a `session/request_permission` that is really pi asking the user a
/// multiple-choice question, and convert it into a [`QuestionSpec`] so it renders
/// in the SAME interactive card as the codeg-mcp ask tool.
///
/// pi has no dedicated question channel: `ctx.ui.select` from an extension
/// becomes an `extension_ui_request`, which pi-acp translates into a permission
/// request whose `toolCall` is a synthetic `{toolCallId: "pi-ui-<id>", kind:
/// "other", status: "pending", rawInput: {method: "select", title, options:
/// [...]}}` and whose permission options are the choices, keyed
/// `choice-<index>` (verified against pi-acp 0.0.33 on a live run). Without this
/// the choices render as a generic approval card that dumps that JSON verbatim.
///
/// Returns `None` — leaving the caller on the untouched permission path — for
/// anything that does not fingerprint as pi's select, and for a select the card
/// could not represent FAITHFULLY: more than [`MAX_OPTIONS`] choices (truncating
/// would hide choices the user must be able to pick), fewer than
/// [`MIN_OPTIONS`], or duplicate/blank labels (the label is the card's selection
/// identity, so a duplicate would answer pi with the wrong index). Those keep
/// today's approval card, which lists every option as its own button.
///
/// `options` is `(optionId, name)` in wire order.
pub fn parse_pi_select_ask(tool_call: &Value, options: &[(String, String)]) -> Option<PiSelectAsk> {
    let id = tool_call
        .get("toolCallId")
        .or_else(|| tool_call.get("tool_call_id"))
        .and_then(|v| v.as_str())?;
    if !id.starts_with(PI_EXTENSION_UI_ID_PREFIX) {
        return None;
    }
    let raw_input = tool_call
        .get("rawInput")
        .or_else(|| tool_call.get("raw_input"))?;
    if raw_input.get("method").and_then(|v| v.as_str()) != Some("select") {
        return None;
    }
    // The dialog prompt: `rawInput.title` is the extension's own text, while the
    // tool call's `title` falls back to a bare `Pi select` when it has none.
    let question = raw_input
        .get("title")
        .and_then(|v| v.as_str())
        .or_else(|| tool_call.get("title").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&options.len()) {
        return None;
    }
    let mut choices = Vec::with_capacity(options.len());
    let mut option_ids = Vec::with_capacity(options.len());
    let mut seen = std::collections::HashSet::new();
    for (option_id, name) in options {
        if !option_id.starts_with(PI_CHOICE_OPTION_PREFIX) {
            return None;
        }
        let label = name.trim();
        if label.is_empty() || label.chars().count() > MAX_QUESTION_TEXT_CHARS {
            return None;
        }
        if !seen.insert(label) {
            return None;
        }
        choices.push(QuestionOption {
            label: label.to_string(),
            // pi's select carries no per-option description; the card renders
            // fine without one.
            description: String::new(),
        });
        option_ids.push((label.to_string(), option_id.clone()));
    }
    Some(PiSelectAsk {
        spec: QuestionSpec {
            id: uuid::Uuid::new_v4().to_string(),
            question: question.chars().take(MAX_QUESTION_TEXT_CHARS).collect(),
            header: synthesize_header(question),
            // `ctx.ui.select` resolves to ONE value; pi-acp's reply carries a
            // single `optionId`.
            multi_select: false,
            options: choices,
            is_secret: false,
            allow_other: false,
        },
        option_ids,
    })
}

/// The permission `optionId` that answers pi with what the user picked, or
/// `None` when the card produced nothing pi can accept: a declined card, or a
/// free-text "Other" answer (the card hides "Other" for this ask —
/// `allow_other: false` — since pi's select can only be answered with one of ITS
/// options; the check stays as the backstop). `None` means reply `Cancelled`,
/// which pi-acp forwards to the extension as `{cancelled: true}` — the same
/// thing `ctx.ui.select` returns when a TUI user presses Escape.
pub fn pi_select_option_id(outcome: &QuestionOutcome, ask: &PiSelectAsk) -> Option<String> {
    if outcome.declined {
        return None;
    }
    let picked = outcome.answers.first()?.selected.first()?;
    ask.option_ids
        .iter()
        .find(|(label, _)| label == picked)
        .map(|(_, option_id)| option_id.clone())
}

/// True when a host's name for a tool is codeg's OWN `ask_user_question`
/// companion tool, in whatever spelling the host composed it
/// (`mcp__codeg-mcp__ask_user_question` from claude-agent-acp,
/// `codeg-mcp/ask_user_question`, `codeg-mcp: ask_user_question`, …). Separators
/// are folded and case is ignored ([`crate::acp::delegation::is_codeg_mcp_tool`]).
///
/// BOTH halves have to be present, and nothing else — the server name codeg
/// itself injects (`codeg-mcp`, see `acp::connection::inject_codeg_mcp`) AND the
/// tool name: a server named `other-codeg-mcp` is not codeg's.
/// The frontend can afford a bare `*ask_user_question` suffix rule because a
/// wrong match there only picks a nicer card; this one unlocks an AUTO-APPROVAL
/// of a blocked `session/request_permission`, and a third-party MCP server's
/// similarly named tool is the user's to approve, not codeg's.
///
/// Auto-approving codeg's own ask tool is not a permission being skipped: the
/// tool's entire effect is to put the interactive question card on screen and
/// block until the user answers it. The consent IS the next dialog, so gating it
/// behind a generic "run this tool?" card asks the user to approve being asked.
pub fn is_codeg_ask_tool_name(name: &str) -> bool {
    crate::acp::delegation::is_codeg_mcp_tool(name, "ask_user_question")
}

/// The id prefix antigravity-acp gives the synthetic tool call of one of its
/// own questions: `server.py::_ask_user_handler` mints
/// `interaction_<8 hex>` for each question it asks (the model's `ask_question`,
/// asked one question at a time, and the workspace-trust prompt alike). It is
/// the only producer of that prefix in 1.4.1, 1.4.3 and 1.4.4.
pub const ANTIGRAVITY_INTERACTION_ID_PREFIX: &str = "interaction_";

/// True when `id` has the shape of an antigravity-acp question's tool call id
/// (see [`ANTIGRAVITY_INTERACTION_ID_PREFIX`]). The prefix alone says nothing
/// about the agent, so callers must also check that the connection is
/// antigravity-acp's (`SessionState::antigravity_interactions`).
pub fn is_antigravity_interaction_id(id: &str) -> bool {
    id.strip_prefix(ANTIGRAVITY_INTERACTION_ID_PREFIX)
        .is_some_and(|rest| !rest.is_empty())
}

/// Antigravity 原生交互通过权限选项承载答案，保留文字到 optionId 的映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityAsk {
    pub spec: QuestionSpec,
    pub option_ids: Vec<(String, String)>,
}

/// 识别 antigravity-acp 1.4.1 的交互请求，而非模型调用 ask_question 的参数。
/// 实测 title 是问题正文、rawInput 为空，选项位于请求外层。
/// 调用方还必须校验连接是 antigravity-acp（`SessionState::antigravity_interactions`），避免接管其他代理的权限请求。
pub fn parse_antigravity_ask(
    tool_call: &Value,
    options: &[(String, String)],
) -> Option<AntigravityAsk> {
    let id = tool_call.get("toolCallId")?.as_str()?;
    if !is_antigravity_interaction_id(id) || !(MIN_OPTIONS..=MAX_OPTIONS).contains(&options.len()) {
        return None;
    }
    if let Some(kind) = tool_call.get("kind").and_then(Value::as_str) {
        if kind != "other" {
            return None;
        }
    }
    if let Some(status) = tool_call.get("status").and_then(Value::as_str) {
        if status != "pending" {
            return None;
        }
    }
    if let Some(raw_input) = tool_call.get("rawInput") {
        let is_empty_or_null = raw_input.is_null()
            || raw_input.as_object().is_some_and(serde_json::Map::is_empty);
        if !is_empty_or_null {
            return None;
        }
    }
    let question = tool_call.get("title")?.as_str()?.trim();
    if question.is_empty() || question.chars().count() > MAX_QUESTION_TEXT_CHARS {
        return None;
    }
    let mut choices = Vec::with_capacity(options.len());
    let mut option_ids = Vec::with_capacity(options.len());
    let mut labels = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
    for (id, name) in options {
        let label = name.trim();
        if id.trim().is_empty()
            || label.is_empty()
            || label.chars().count() > MAX_QUESTION_TEXT_CHARS
            || !labels.insert(label)
            || !ids.insert(id)
        {
            return None;
        }
        choices.push(QuestionOption {
            label: label.to_string(),
            description: String::new(),
        });
        option_ids.push((label.to_string(), id.clone()));
    }
    Some(AntigravityAsk {
        spec: QuestionSpec {
            id: uuid::Uuid::new_v4().to_string(),
            question: question.to_string(),
            header: synthesize_header(question),
            // ACP 权限响应只接受一个 optionId，原生代理逐题发送交互请求。
            multi_select: false,
            options: choices,
            is_secret: false,
            allow_other: false,
        },
        option_ids,
    })
}

/// 只回传本题的一个原生选项；取消或无法表达的自由文本不伪装为首项。
pub fn antigravity_option_id(outcome: &QuestionOutcome, ask: &AntigravityAsk) -> Option<String> {
    if outcome.declined || outcome.answers.len() != 1 {
        return None;
    }
    let answer = &outcome.answers[0];
    if answer.question != ask.spec.question || answer.selected.len() != 1 {
        return None;
    }
    ask.option_ids
        .iter()
        .find(|(label, _)| label == &answer.selected[0])
        .map(|(_, id)| id.clone())
}

/// Serialize a resolved [`QuestionOutcome`] into grok's `AskUserQuestionExtResponse`
/// — the reply to a `_x.ai/ask_user_question` ext request. Verified against grok
/// 0.2.101 on a real run: the response is internally tagged by `outcome`; the
/// `accepted` variant carries an `answers` map keyed by the QUESTION TEXT (grok's
/// questions have no id and it correlates the answer by text) whose value is a
/// bare string for single-select or an array for multi-select (grok's
/// `StringOrVec`), plus an empty `partial_answers`. A declined card maps to
/// `skip_interview` (a variant grok's enum accepts). A wrong shape only makes grok
/// fall back to inert rendering, so this can never regress the pre-bridge state.
pub fn build_grok_ext_response(outcome: &QuestionOutcome) -> Value {
    if outcome.declined {
        return grok_ext_skip_response();
    }
    let mut answers = serde_json::Map::new();
    for item in &outcome.answers {
        let value = if item.multi_select {
            Value::Array(item.selected.iter().cloned().map(Value::String).collect())
        } else {
            // Single-select keeps exactly one label (capped in `build_outcome`);
            // grok's `StringOrVec` wants a bare string here, not a 1-element array.
            match item.selected.first() {
                Some(label) => Value::String(label.clone()),
                None => continue,
            }
        };
        answers.insert(item.question.clone(), value);
    }
    serde_json::json!({
        "outcome": "accepted",
        "answers": Value::Object(answers),
        "partial_answers": Value::Object(serde_json::Map::new()),
    })
}

/// The `_x.ai/ask_user_question` reply for a declined card or an ask that was
/// canceled/torn down before the user submitted (the answer one-shot dropped).
/// Grok's `skip_interview` outcome — chosen over `cancelled` because the ACP
/// response enum only exposes `Accepted`/`ChatAboutThis`/`SkipInterview`.
pub fn grok_ext_skip_response() -> Value {
    serde_json::json!({ "outcome": "skip_interview" })
}

/// One selectable choice lifted from a schema property: the display `label`
/// (`title`, falling back to the wire value) and the `value` (`const` / `enum`
/// entry) the accept response must send back. The two differ when a generic
/// MCP server elicits with `enum` + `enumNames` (an adapter may normalize that to
/// `oneOf` with `const` ≠ `title`); codex's own `request_user_input` sets them
/// identical. Each choice's `description` is displayed separately from its
/// label on the card, regardless of which peer supplied the form.
struct ElicitationChoice {
    label: String,
    value: String,
    /// The option's own `description`, when the wire carries one.
    description: Option<String>,
}

fn string_prop_choices(s: &StringPropertySchema) -> Vec<ElicitationChoice> {
    if let Some(one_of) = &s.one_of {
        return one_of
            .iter()
            .map(|o| ElicitationChoice {
                label: if o.title.trim().is_empty() {
                    o.value.clone()
                } else {
                    o.title.clone()
                },
                value: o.value.clone(),
                description: o.description.clone(),
            })
            .collect();
    }
    if let Some(values) = &s.enum_values {
        return values
            .iter()
            .map(|v| ElicitationChoice {
                label: v.clone(),
                value: v.clone(),
                description: None,
            })
            .collect();
    }
    Vec::new()
}

fn multi_select_choices(items: &MultiSelectItems) -> Vec<ElicitationChoice> {
    match items {
        MultiSelectItems::Titled(t) => t
            .options
            .iter()
            .map(|o| ElicitationChoice {
                label: if o.title.trim().is_empty() {
                    o.value.clone()
                } else {
                    o.title.clone()
                },
                value: o.value.clone(),
                description: o.description.clone(),
            })
            .collect(),
        MultiSelectItems::String(u) => u
            .values
            .iter()
            .map(|v| ElicitationChoice {
                label: v.clone(),
                value: v.clone(),
                description: None,
            })
            .collect(),
        // `MultiSelectItems` is `#[non_exhaustive]`; an unknown item kind
        // yields no options — the question degrades to free text.
        _ => Vec::new(),
    }
}

/// How one form field's answer must be typed in the elicitation response.
/// MCP servers validate the accepted content against their schema, so a
/// boolean/number field answered with a string would be rejected — each
/// answer is rebuilt into the schema's own primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElicitationFieldKind {
    /// Single-select or free-text string → bare string.
    Text,
    /// Multi-select array → string array.
    MultiSelect,
    /// Yes/No choice → JSON boolean.
    Boolean,
    /// Free-text parsed as f64 → JSON number (unparseable answers are omitted).
    Number,
    /// Free-text parsed as i64 → JSON integer (unparseable answers are omitted).
    Integer,
}

/// The response-side rebuild plan for one schema property, parallel (same
/// index) to the [`QuestionSpec`] minted for it. Keeps the property id, the
/// primitive kind, and the label→value map for choice fields — everything
/// [`build_elicitation_response`] needs that [`QuestionSpec`] (a shared wire
/// type the card renders) must not carry.
pub struct ElicitationField {
    /// Separate companion property carrying custom "Other" text when the peer
    /// reads free-text answers outside the main field (MiniMax `<id>__other`,
    /// Antigravity and Kimi Code `q<n>_other`, and any form that pairs an
    /// `other` option with an `<id>_other` text, see [`other_option_fields`]).
    pub other_field_id: Option<String>,
    /// The main field also says that the answer is in the companion: this value
    /// is sent there whenever the companion carries text.
    pub other_option: Option<&'static str>,
    /// Omit a `MultiSelect` main key when only "Other" text was supplied
    /// (empty option array). Enabled only for Antigravity and Kimi Code
    /// `q<n>` fields paired with a `q<n>_other` companion so MiniMax and all
    /// other peers keep emitting `[]`.
    pub omit_empty_multi_select: bool,
    /// Schema property name — the key the accepted content is sent under.
    pub id: String,
    pub kind: ElicitationFieldKind,
    /// Display label → wire value for choice fields. A label the user typed
    /// via "Other" (absent here) is sent verbatim.
    pub value_by_label: std::collections::HashMap<String, String>,
}

/// A form elicitation that renders as ask-card questions.
pub struct ElicitationQuestions {
    pub specs: Vec<QuestionSpec>,
    /// Parallel to `specs` (same index).
    pub fields: Vec<ElicitationField>,
    /// The elicitation's `toolCallId`. The connection handler keys the
    /// synthesized in-stream result card to it, so the live card and the
    /// reloaded history card are one card. `None` when the wire carried no
    /// session scope tool_call_id.
    pub tool_call_id: Option<String>,
}

/// One selectable option of an approval-style elicitation, shaped for the
/// permission card (`PermissionOptionInfo` mirrors these fields 1:1).
pub struct ElicitationApprovalOption {
    pub option_id: String,
    pub label: String,
    /// `allow_once` / `allow_always` / `reject_once` — the permission-option
    /// kinds the frontend already styles.
    pub kind: &'static str,
}

/// The reserved option id for rejecting an approval-style elicitation.
pub const ELICITATION_DECLINE_OPTION_ID: &str = "__decline";

/// A form elicitation that renders through the PERMISSION card rather than the
/// ask card: a message-only confirm (a form with no renderable fields).
pub struct ElicitationApproval {
    /// The human prompt ("Allow tool call?" / the MCP server's message).
    pub message: String,
    /// The tool call this approval correlates to, when the wire carried one.
    pub tool_call_id: Option<String>,
    /// The selectable options in display order; always ends with the
    /// [`ELICITATION_DECLINE_OPTION_ID`] entry.
    pub options: Vec<ElicitationApprovalOption>,
}

/// How a form `elicitation/create` request must be presented.
pub enum ElicitationPlan {
    Questions(ElicitationQuestions),
    Approval(ElicitationApproval),
}

/// A synthetic free-text "Other" companion field named `<questionId>__other`
/// (`__other1`, `__other2`… on collision). The card offers its own "Other" on
/// every question, so companions are skipped and the typed answer rides the
/// main field.
fn is_other_companion(id: &str) -> bool {
    let Some(pos) = id.rfind("__other") else {
        return false;
    };
    pos > 0 && id[pos + "__other".len()..].chars().all(|c| c.is_ascii_digit())
}

/// Who sent this `elicitation/create` — and the ONLY thing that may unlock an
/// agent-specific fixup in this parser. The identity comes from the
/// connection, not from the payload: `_meta` is an OPEN namespace, and the
/// agents also forward arbitrary MCP-server forms through this request.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ElicitationPeer {
    /// Anything without a reading of its own (DeepSeek, Qoder, Factory Droid,
    /// and every custom agent the user turned form questions on for). The form
    /// is parsed generically.
    Other,
    /// OpenCode 2, whose question forms pair every select field `<id>` with a
    /// free-text `<id>_custom` companion (see [`is_opencode_custom_companion`]).
    /// Otherwise parsed generically.
    OpenCode,
    /// MiniMax Code (`mcode acp`), whose `ask_user` questionnaire arrives as one
    /// field per step: `title` is the question, `description` the step's
    /// optional supporting context, each choice's `const` its option id.
    /// Every step with options gets a free-text `<id>__other` companion (see
    /// [`minimax_other_fields`]) that the typed-in answer must be written to.
    MiniMax,
    /// Antigravity CLI (`agy acp`), whose `ask_question` arrives as flattened
    /// `q<n>` choice fields paired with plain-string `q<n>_other` free-text
    /// companions (see [`numbered_other_fields`]). `title` is the question
    /// and no header is sent; each choice's `const` is its 1-based option id.
    Antigravity,
    /// Kimi Code (`kimi acp`), whose `AskUserQuestion` arrives as `q<n>` choice
    /// fields counted from 0, paired from 2.12.0 with plain-string `q<n>_other`
    /// free-text companions (before, a question took no typed answer). `title`
    /// is the question's header, or the question when it has none; the
    /// questions themselves are in the request's `message` alone (see
    /// [`kimi_questions`]). Each choice's `const` is its label.
    KimiCode,
}

/// True when `id` is the free-text companion OpenCode 2 puts beside a select
/// field: `<field>_custom`, next to a `<field>` that offers choices. OpenCode
/// marks it with nothing but the name — `custom: true` on a question field
/// becomes a select plus a `"<title> (other)"` string property
/// (`packages/cli/src/acp/elicitation.ts` `other` / `customKey`, 2.2.0) — so,
/// the rule is trusted only on an OpenCode connection, where the card's own "Other" input stands in for it.
///
/// The typed answer then rides under the select field's own id
/// ([`build_elicitation_response`] writes every value there), which OpenCode
/// accepts: its question fields are `custom`, so a value outside the options
/// is the user's own answer (`core/src/form.ts`).
fn is_opencode_custom_companion(
    properties: &BTreeMap<String, ElicitationPropertySchema>,
    id: &str,
) -> bool {
    let Some(field) = id.strip_suffix("_custom") else {
        return false;
    };
    match properties.get(field) {
        Some(ElicitationPropertySchema::String(s)) => !string_prop_choices(s).is_empty(),
        Some(ElicitationPropertySchema::Array(_)) => true,
        _ => false,
    }
}

/// MiniMax names companions `<id>__other`, appending underscores on collision.
/// Match the emitted title and plain-string shape as well as the name so real
/// questions whose ids contain `__other` remain visible.
fn minimax_other_fields(
    properties: &BTreeMap<String, ElicitationPropertySchema>,
) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for (id, property) in properties {
        let title = match property {
            ElicitationPropertySchema::String(s) if !string_prop_choices(s).is_empty() => {
                s.title.as_deref()
            }
            ElicitationPropertySchema::Array(a) => a.title.as_deref(),
            _ => continue,
        };
        let Some(title) = title else { continue };
        let prefix = format!("{id}__other");
        let expected_title = format!("{title} — Other");
        for (candidate, property) in properties {
            let Some(suffix) = candidate.strip_prefix(&prefix) else {
                continue;
            };
            if !suffix.chars().all(|c| c == '_') {
                continue;
            }
            if let ElicitationPropertySchema::String(s) = property {
                if s.title.as_deref() == Some(expected_title.as_str())
                    && string_prop_choices(s).is_empty()
                {
                    result.insert(id.clone(), candidate.clone());
                    break;
                }
            }
        }
    }
    result
}

/// Parse an `agy acp` question key (`q1`, `q2`, ..., `q10`) into its 1-based
/// numeric index. Rejects `q0`, leading zeros (`q01`), non-numeric suffixes,
/// and `usize` overflow.
fn antigravity_question_index(id: &str) -> Option<usize> {
    let digits = id.strip_prefix('q')?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    digits.parse::<usize>().ok()
}

/// A Kimi Code question key (`q0`, `q1`, ...) as its index.
fn kimi_question_index(id: &str) -> Option<usize> {
    match id {
        "q0" => Some(0),
        id => antigravity_question_index(id),
    }
}

/// The questions of a Kimi Code form by field: Kimi joins them with line breaks
/// into the request's `message`, in the order of the fields
/// (`questionRequestToElicitationParams` in its `question.ts`, 2.12.0). When
/// one of several has a line break of its own they can't be told apart, and
/// each field gets the whole message, numbered as Kimi numbers the questions it
/// asks one by one. No two fields share a text, by which an answer finds its
/// field again.
fn kimi_questions(
    raw: &Value,
    properties: &BTreeMap<String, ElicitationPropertySchema>,
) -> BTreeMap<String, String> {
    let mut ids: Vec<(usize, &String)> = properties
        .keys()
        .filter_map(|id| Some((kimi_question_index(id)?, id)))
        .collect();
    ids.sort_unstable();
    let message = raw.get("message").and_then(Value::as_str).unwrap_or_default();
    if message.trim().is_empty() {
        return BTreeMap::new();
    }
    let lines: Vec<&str> = message.split('\n').collect();
    let told_apart: std::collections::HashSet<&str> = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    let one_each = lines.len() == ids.len() && told_apart.len() == ids.len();
    let count = ids.len();
    ids.into_iter()
        .enumerate()
        .map(|(at, (_, id))| {
            let text = if count == 1 {
                message.to_string()
            } else if one_each {
                lines[at].to_string()
            } else {
                format!("({}/{count}) {message}", at + 1)
            };
            (id.clone(), text)
        })
        .collect()
}

/// `agy acp` and Kimi Code pair each choice question `q<n>` (a key `index_of`
/// reads) with a plain-string `q<n>_other` free-text companion. Matched
/// strictly by key shape and schema shape (no English title/description
/// heuristics) so unrelated `foo_other`, standalone `q1_other`, plain-text `q1`,
/// and choice-typed `q1_other` stay untouched.
fn numbered_other_fields(
    properties: &BTreeMap<String, ElicitationPropertySchema>,
    index_of: fn(&str) -> Option<usize>,
) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for (id, property) in properties {
        if index_of(id).is_none() {
            continue;
        }
        let is_choice = match property {
            ElicitationPropertySchema::String(s) => {
                !string_prop_choices(s).is_empty()
                    || s.one_of.is_some()
                    || s.enum_values.is_some()
            }
            ElicitationPropertySchema::Array(_) => true,
            _ => false,
        };
        if !is_choice {
            continue;
        }
        let candidate = format!("{id}_other");
        if let Some(ElicitationPropertySchema::String(other)) = properties.get(&candidate) {
            if string_prop_choices(other).is_empty()
                && other.one_of.is_none()
                && other.enum_values.is_none()
            {
                result.insert(id.clone(), candidate);
            }
        }
    }
    result
}

/// The value of a form's own "my answer is not listed" option.
const OTHER_OPTION_VALUE: &str = "other";

/// Choice fields that offer their own `other` option and put the text typed for
/// it in a plain-string `<id>_other` beside them, as field → companion.
///
/// Factory Droid's `AskUser` form (`droid` 1.17.0):
/// `question_<n>` with `{"const": "other", "title": "Other answer"}` last, and
/// `question_<n>_other`. It reads a typed answer only from the pair (`"other"`
/// in the main field, the text in the companion) and takes any other value as
/// the question being cancelled. The form says all of that by itself, so this
/// is read off its shape and not off who sent it.
///
/// The card has an "Other" of its own on every question: the option and the
/// companion are left out of it, and written by [`build_elicitation_response`].
fn other_option_fields(
    properties: &BTreeMap<String, ElicitationPropertySchema>,
) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    for (id, property) in properties {
        let choices = match property {
            ElicitationPropertySchema::String(s) => string_prop_choices(s),
            ElicitationPropertySchema::Array(a) => multi_select_choices(&a.items),
            _ => continue,
        };
        if !choices.iter().any(|c| c.value == OTHER_OPTION_VALUE) {
            continue;
        }
        let candidate = format!("{id}_other");
        if let Some(ElicitationPropertySchema::String(other)) = properties.get(&candidate) {
            if string_prop_choices(other).is_empty() {
                result.insert(id.clone(), candidate);
            }
        }
    }
    result
}

/// Whether an OpenCode 2 `elicitation/create` is its `question` tool's form:
/// one `q<n>` field per question, each optionally beside its `q<n>_custom`
/// companion (`core/src/tool/plugin/question.ts` `toField`, 2.2.0). OpenCode
/// elicits one other form, the web-search provider choice
/// (`core/src/tool/plugin/websearch.ts`, a `choice` field), which codeg does not
/// ask the user: it is declined, and the search fails over to the model.
pub fn is_opencode_question_form(raw: &Value) -> bool {
    let Some(properties) = raw
        .get("requestedSchema")
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let is_question_key = |key: &str| {
        key.strip_prefix('q')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    !properties.is_empty()
        && properties.keys().any(|key| is_question_key(key))
        && properties.keys().all(|key| {
            is_question_key(key) || key.strip_suffix("_custom").is_some_and(is_question_key)
        })
}

/// The elicitation reply that ANSWERS an OpenCode question with nothing:
/// `accept` with no content. OpenCode then hands the model "Unanswered" for
/// each question and the turn goes on (`core/src/tool/plugin/question.ts`
/// `toModelContent`). Used where codeg cannot ask the user (the ask feature is
/// off, another question is already open): a `decline` there would read to
/// OpenCode as the user DISMISSING the question, which ends the turn.
pub fn elicitation_unanswered_response() -> CreateElicitationResponse {
    CreateElicitationResponse::new(ElicitationAction::Accept(ElicitationAcceptAction::new()))
}

/// True when the raw schema property carries the shared custom-answer marker
/// (`_meta._askUserQuestionCustomAnswer.isCustomAnswer`), i.e. it is the
/// free-text "Other" companion of a sibling select question.
///
/// The key carries no agent namespace on purpose, so every ask bridge's
/// companion is recognized the same way, whatever it is named. Read at
/// `_meta._askUserQuestionCustomAnswer` and at its later home
/// `_meta.jetbrains.air.customAnswer`; the value is either
/// `{questionId, isCustomAnswer: true}` or a bare `true`.
///
/// This reads the raw JSON: the typed schema property structs carry no
/// `_meta`.
fn is_custom_answer_property(raw: &Value, id: &str) -> bool {
    let Some(meta) = raw
        .get("requestedSchema")
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get(id))
        .and_then(|prop| prop.get("_meta"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let is_marked = |marker: &Value| match marker {
        Value::Bool(marked) => *marked,
        marker => marker
            .get("isCustomAnswer")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    meta.get("_askUserQuestionCustomAnswer")
        .is_some_and(is_marked)
        || crate::acp::air_contract::air_meta_value(Some(meta), "customAnswer")
            .is_some_and(is_marked)
}

/// Classify a form `elicitation/create` request (the raw JSON params) into its
/// presentation plan. Every shape must resolve to SOMETHING the user can act
/// on — an unhandled one would stall or silently reject the agent's blocked
/// request:
///
///   * Forms with no renderable fields (message-only MCP confirms) →
///     [`ElicitationApproval`] with Accept/Decline.
///   * Everything else (an agent's own questions, generic MCP forms) →
///     [`ElicitationQuestions`]: string `oneOf`/`enum` render as choices
///     (title displayed, `const` sent back), plain strings/numbers/integers as
///     free text, booleans as Yes/No, arrays as multi-select; the free-text
///     companion is skipped (the card has its own "Other").
///
/// `peer` is who the connection is talking to — see [`ElicitationPeer`].
///
/// Counts are clamped to codeg's bounds because
/// [`crate::acp::manager::ConnectionManager::register_question`] re-runs
/// [`validate_specs`]. Errors only on non-form / undeserializable requests,
/// which the connection handler turns into a graceful decline.
pub fn classify_elicitation(
    raw: &Value,
    peer: ElicitationPeer,
) -> Result<ElicitationPlan, String> {
    let req: CreateElicitationRequest = serde_json::from_value(raw.clone())
        .map_err(|e| format!("unparseable elicitation request: {e}"))?;
    let ElicitationMode::Form(form) = &req.mode else {
        // codeg only advertises `elicitation.form`.
        return Err("elicitation is not form mode".to_string());
    };
    let message: String = req
        .message
        .trim()
        .chars()
        .take(MAX_QUESTION_TEXT_CHARS)
        .collect();
    let tool_call_id = match &form.scope {
        ElicitationScope::Session(s) => s.tool_call_id.as_ref().map(|t| t.0.to_string()),
        _ => None,
    };
    let mut questions = parse_form_questions(form, raw, peer, &message);
    if questions.specs.is_empty() {
        // A form with nothing to fill in is a bare confirmation.
        return Ok(ElicitationPlan::Approval(ElicitationApproval {
            message,
            tool_call_id,
            options: vec![
                ElicitationApprovalOption {
                    option_id: "accept".to_string(),
                    label: "Accept".to_string(),
                    kind: "allow_once",
                },
                decline_approval_option(),
            ],
        }));
    }
    // Carry the elicitation's tool_call_id so the connection handler can key the
    // synthesized in-stream result card to it. (Qoder streams its ask as a
    // tool_call of its own, so the handler synthesizes no card there.)
    questions.tool_call_id = tool_call_id;
    Ok(ElicitationPlan::Questions(questions))
}

fn decline_approval_option() -> ElicitationApprovalOption {
    ElicitationApprovalOption {
        option_id: ELICITATION_DECLINE_OPTION_ID.to_string(),
        label: "Decline".to_string(),
        kind: "reject_once",
    }
}

/// Convert a form's schema properties into ask-card questions + their typed
/// rebuild plans (see [`classify_elicitation`] for the shape taxonomy). A
/// property with no usable choices renders as free text (the card's
/// always-present "Other" input) — including plain strings, numbers, integers,
/// and choice fields whose options were all empty/duplicate.
///
/// For a sole rendered generic question without property prose, the trimmed,
/// bounded request `message` supplies the question before the title/id fallback.
/// MiniMax, Antigravity and Kimi Code retain their own orientation rules.
fn parse_form_questions(
    form: &agent_client_protocol::schema::v1::ElicitationFormMode,
    raw: &Value,
    peer: ElicitationPeer,
    message: &str,
) -> ElicitationQuestions {
    let minimax_companions = if peer == ElicitationPeer::MiniMax {
        minimax_other_fields(&form.requested_schema.properties)
    } else {
        BTreeMap::new()
    };
    let numbered_companions = match peer {
        ElicitationPeer::Antigravity => {
            numbered_other_fields(&form.requested_schema.properties, antigravity_question_index)
        }
        ElicitationPeer::KimiCode => {
            numbered_other_fields(&form.requested_schema.properties, kimi_question_index)
        }
        _ => BTreeMap::new(),
    };
    let kimi_questions = if peer == ElicitationPeer::KimiCode {
        kimi_questions(raw, &form.requested_schema.properties)
    } else {
        BTreeMap::new()
    };
    let other_option_companions = if peer == ElicitationPeer::Other {
        other_option_fields(&form.requested_schema.properties)
    } else {
        BTreeMap::new()
    };
    // `agy acp` tells its model of no limit, so what it asks past the tool's
    // own caps is shown rather than cut.
    let (max_questions, max_options) = if peer == ElicitationPeer::Antigravity {
        (MAX_FORM_QUESTIONS, MAX_FORM_OPTIONS)
    } else {
        (MAX_QUESTIONS, MAX_OPTIONS)
    };
    // `properties` is a BTreeMap (lexicographical: q1, q10, q2, ...). Sort
    // numerically for Antigravity so q10 is asked last.
    let ordered_properties: Vec<(&String, &ElicitationPropertySchema)> =
        if peer == ElicitationPeer::Antigravity {
            let mut entries: Vec<(&String, &ElicitationPropertySchema)> =
                form.requested_schema.properties.iter().collect();
            entries.sort_by_key(|(id, _)| {
                let idx = antigravity_question_index(id);
                (idx.is_none(), idx.unwrap_or(usize::MAX), id.as_str())
            });
            entries
        } else {
            form.requested_schema.properties.iter().collect()
        };
    let mut specs = Vec::new();
    let mut fields = Vec::new();
    let mut message_fallback_needs_header = None;
    for (id, prop) in ordered_properties {
        // Skip synthetic free-text "Other" companion fields: the name-based
        // `<id>__other[N]` shape, and any adapter's `_meta`-marked companion.
        // The card always offers its own "Other" input, so a companion would
        // render as a duplicate question.
        // Checked before the question cap so the last question's companion
        // does not trigger a false truncation warning.
        if (peer != ElicitationPeer::MiniMax && is_other_companion(id))
            || minimax_companions.values().any(|companion| companion == id)
            || numbered_companions
                .values()
                .any(|companion| companion == id)
            || other_option_companions
                .values()
                .any(|companion| companion == id)
            || is_custom_answer_property(raw, id)
            || (peer == ElicitationPeer::OpenCode
                && is_opencode_custom_companion(&form.requested_schema.properties, id))
        {
            continue;
        }
        if specs.len() == max_questions {
            tracing::warn!(target: "codeg_lib::acp::question",
                "[elicitation] dropping question(s) past the max of {max_questions}"
            );
            break;
        }
        let (title, description, kind, multi_select, choices) = match prop {
            ElicitationPropertySchema::String(s) => (
                s.title.clone(),
                s.description.clone(),
                ElicitationFieldKind::Text,
                false,
                string_prop_choices(s),
            ),
            ElicitationPropertySchema::Array(a) => (
                a.title.clone(),
                a.description.clone(),
                ElicitationFieldKind::MultiSelect,
                true,
                multi_select_choices(&a.items),
            ),
            ElicitationPropertySchema::Boolean(b) => (
                b.title.clone(),
                b.description.clone(),
                ElicitationFieldKind::Boolean,
                false,
                vec![
                    ElicitationChoice {
                        label: "Yes".to_string(),
                        value: "true".to_string(),
                        description: None,
                    },
                    ElicitationChoice {
                        label: "No".to_string(),
                        value: "false".to_string(),
                        description: None,
                    },
                ],
            ),
            ElicitationPropertySchema::Number(n) => (
                n.title.clone(),
                n.description.clone(),
                ElicitationFieldKind::Number,
                false,
                Vec::new(),
            ),
            ElicitationPropertySchema::Integer(i) => (
                i.title.clone(),
                i.description.clone(),
                ElicitationFieldKind::Integer,
                false,
                Vec::new(),
            ),
            // `ElicitationPropertySchema` is `#[non_exhaustive]`; a future
            // property type has no rendering here, so skip it (the agent
            // reads the missing key as unanswered and proceeds).
            _ => continue,
        };
        // Which string is the question and which is the tab label:
        // `description` is the prose and `title` the label.
        //
        // MiniMax puts the question in `title`, and its `description` is
        // the step's supporting prose (or, on a step without options, the
        // input placeholder "Others..."), never a short label: MiniMax sends
        // no header at all. So the chip is synthesized from the question —
        // MiniMax's contract keeps the question self-contained and lets a UI
        // hide the description.
        let title_is_question_without_header =
            matches!(peer, ElicitationPeer::MiniMax | ElicitationPeer::Antigravity);
        let no_header = None;
        let kimi_question = kimi_questions.get(id).cloned();
        let (question_text, header_text) = if title_is_question_without_header {
            (&title, &no_header)
        } else if kimi_question.is_some() {
            // A title that only repeats the question is no header.
            let header = if kimi_question == title { &no_header } else { &title };
            (&kimi_question, header)
        } else {
            (&description, &title)
        };
        if !title_is_question_without_header
            && kimi_question.is_none()
            && description.as_deref().is_none_or(|d| d.trim().is_empty())
        {
            // Defer until companion/unsupported fields have been skipped and
            // we know there is exactly one question. Preserve a supplied title.
            message_fallback_needs_header =
                Some(header_text.as_deref().is_none_or(|h| h.trim().is_empty()));
        }
        let question = question_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                header_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(id.as_str());
        let other_option_companion = other_option_companions.get(id);
        // Dedup + clamp option labels exactly like the grok bridge, keeping
        // the label→value map for the response rebuild.
        let mut options = Vec::with_capacity(choices.len().min(max_options));
        let mut value_by_label = std::collections::HashMap::new();
        let mut seen = std::collections::HashSet::new();
        for c in &choices {
            // The card's own "Other" stands in for it.
            if other_option_companion.is_some() && c.value == OTHER_OPTION_VALUE {
                continue;
            }
            let label = c.label.trim();
            if label.is_empty() || seen.contains(label) {
                continue;
            }
            if options.len() == max_options {
                tracing::warn!(target: "codeg_lib::acp::question",
                    "[elicitation] dropping option(s) past the max of {max_options} for field {id}"
                );
                break;
            }
            seen.insert(label.to_string());
            let label: String = label.chars().take(MAX_QUESTION_TEXT_CHARS).collect();
            value_by_label.insert(label.clone(), c.value.clone());
            options.push(QuestionOption {
                label,
                description: c
                    .description
                    .as_deref()
                    .map(|d| d.trim().chars().take(MAX_QUESTION_TEXT_CHARS).collect())
                    .unwrap_or_default(),
            });
        }
        let header = header_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|h| h.chars().take(MAX_HEADER_CHARS).collect())
            .unwrap_or_else(|| synthesize_header(question));
        specs.push(QuestionSpec {
            id: id.clone(),
            question: question.chars().take(MAX_QUESTION_TEXT_CHARS).collect(),
            header,
            multi_select,
            options,
            is_secret: false,
            // Kimi before 2.12.0 takes a listed answer alone, and reads a
            // typed one as no answer.
            allow_other: peer != ElicitationPeer::KimiCode
                || kimi_question_index(id).is_none()
                || numbered_companions.contains_key(id),
        });
        let numbered_other = numbered_companions.get(id);
        fields.push(ElicitationField {
            other_field_id: minimax_companions
                .get(id)
                .or(numbered_other)
                .or(other_option_companion)
                .cloned(),
            other_option: other_option_companion.map(|_| OTHER_OPTION_VALUE),
            omit_empty_multi_select: numbered_other.is_some(),
            id: id.clone(),
            kind,
            value_by_label,
        });
    }
    if specs.len() == 1 && !message.is_empty() {
        if let Some(needs_header) = message_fallback_needs_header {
            specs[0].question = message.to_string();
            if needs_header {
                specs[0].header = synthesize_header(message);
            }
        }
    }
    // `tool_call_id` is filled in by `classify_elicitation` (which reads the
    // form scope); the parser itself only shapes the questions.
    ElicitationQuestions {
        specs,
        fields,
        tool_call_id: None,
    }
}

/// "Yes"/"No" answers (and free-text variants) for a boolean field.
fn parse_bool_answer(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "y" => Some(true),
        "false" | "no" | "n" => Some(false),
        _ => None,
    }
}

/// Serialize a resolved [`QuestionOutcome`] into the elicitation response.
/// The agent keys answers by the schema property id, which [`QuestionOutcome`]
/// drops — so correlate each answered item back to its spec by
/// `(question, header)` (unique per ask) and rebuild the value through the
/// parallel [`ElicitationField`]: chosen labels map back to their wire values
/// (free-text "Other" answers ride verbatim), typed per the field's kind — an
/// answer that can't be coerced (e.g. non-numeric text for a number field) is
/// omitted rather than sent mistyped. A declined card or an empty result maps
/// to `Decline`, which the agent reads as "no answer" and proceeds — never
/// worse than the pre-bridge behavior.
///
/// Every value is written under the MAIN field id, including a free-text
/// "Other": the companion property skipped by [`is_custom_answer_property`] /
/// [`is_other_companion`] is never written back: agents read a choice field's
/// string that matches none of its options as the user's own answer.
///
/// MiniMax is the exception: it reads a choice field's typed-in answer only
/// from the `<id>__other` companion and drops a main-field string that matches
/// none of its option ids. So a field carrying
/// [`ElicitationField::other_field_id`] sends its chosen options under the main
/// id and the user's own text under the companion. For multi-select fields,
/// empty option arrays are still written as `[]` unless
/// [`ElicitationField::omit_empty_multi_select`] is set (Antigravity and Kimi
/// Code `q<n>` fields paired with `q<n>_other`). A field with
/// [`ElicitationField::other_option`] names that option beside the chosen ones
/// as well, whenever the companion has text.
pub fn build_elicitation_response(
    questions: &ElicitationQuestions,
    outcome: &QuestionOutcome,
) -> CreateElicitationResponse {
    if outcome.declined {
        return elicitation_decline_response();
    }
    let mut content: BTreeMap<String, ElicitationContentValue> = BTreeMap::new();
    for item in &outcome.answers {
        let Some(idx) = questions
            .specs
            .iter()
            .position(|s| s.question == item.question && s.header == item.header)
        else {
            continue;
        };
        let field = &questions.fields[idx];
        let mut typed_other = false;
        if let Some(other_id) = &field.other_field_id {
            let other: Vec<_> = item
                .selected
                .iter()
                .filter(|label| !field.value_by_label.contains_key(*label))
                .cloned()
                .collect();
            if !other.is_empty() {
                typed_other = true;
                content.insert(
                    other_id.clone(),
                    ElicitationContentValue::String(other.join("\n")),
                );
            }
        }
        let mut mapped: Vec<String> = item
            .selected
            .iter()
            .filter(|label| {
                field.other_field_id.is_none() || field.value_by_label.contains_key(*label)
            })
            .map(|l| {
                field
                    .value_by_label
                    .get(l)
                    .cloned()
                    .unwrap_or_else(|| l.clone())
            })
            .collect();
        if let Some(option) = field.other_option.filter(|_| typed_other) {
            mapped.push(option.to_string());
        }
        let value = match field.kind {
            ElicitationFieldKind::Text => match mapped.into_iter().next() {
                Some(v) => ElicitationContentValue::String(v),
                None => continue,
            },
            ElicitationFieldKind::MultiSelect => {
                if mapped.is_empty() && field.omit_empty_multi_select {
                    continue;
                }
                ElicitationContentValue::StringArray(mapped)
            }
            ElicitationFieldKind::Boolean => {
                match mapped.first().and_then(|v| parse_bool_answer(v)) {
                    Some(b) => ElicitationContentValue::Boolean(b),
                    None => continue,
                }
            }
            ElicitationFieldKind::Number => {
                match mapped
                    .first()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|f| f.is_finite())
                {
                    Some(f) => ElicitationContentValue::Number(f),
                    None => continue,
                }
            }
            ElicitationFieldKind::Integer => {
                match mapped.first().and_then(|v| v.trim().parse::<i64>().ok()) {
                    Some(i) => ElicitationContentValue::Integer(i),
                    None => continue,
                }
            }
        };
        content.insert(field.id.clone(), value);
    }
    if content.is_empty() {
        return elicitation_decline_response();
    }
    CreateElicitationResponse::new(ElicitationAction::Accept(
        ElicitationAcceptAction::new().content(content),
    ))
}

/// Serialize the user's permission-card choice for an approval-style
/// elicitation. The decline option (and any unknown option id, defensively)
/// maps to `Decline`, an allow choice to a plain `Accept`.
pub fn build_elicitation_approval_response(
    approval: &ElicitationApproval,
    option_id: &str,
) -> CreateElicitationResponse {
    let accepted = option_id != ELICITATION_DECLINE_OPTION_ID
        && approval.options.iter().any(|o| o.option_id == option_id);
    if !accepted {
        return elicitation_decline_response();
    }
    CreateElicitationResponse::new(ElicitationAction::Accept(ElicitationAcceptAction::new()))
}

/// The elicitation reply for a declined / unrenderable / torn-down ask.
/// `Decline` makes the agent proceed with its own judgment (it reads it as no
/// answer), so no path through the bridge can regress the pre-bridge behavior.
pub fn elicitation_decline_response() -> CreateElicitationResponse {
    CreateElicitationResponse::new(ElicitationAction::Decline)
}

/// The elicitation reply when the pending card is torn down without a user
/// choice (turn cancel, disconnect).
pub fn elicitation_cancel_response() -> CreateElicitationResponse {
    CreateElicitationResponse::new(ElicitationAction::Cancel)
}

/// Build the `raw_input` (questions) for the in-stream `AskQuestionResultCard`
/// codeg synthesizes for a native ask that resolves out-of-band rather than as a
/// completed stream tool_call. Three callers: grok (answers over the
/// `_x.ai/ask_user_question` ext round-trip — `handle_grok_ask_user_question`),
/// codex `request_user_input` (answers over the `elicitation/create` round-trip
/// — `handle_elicitation_request`), and pi's extension-UI `select` (answers over
/// the `session/request_permission` round-trip — `try_bridge_pi_select_ask`).
/// None of them emits a completed tool result into the ACP stream, so the
/// connection handler emits this once the user submits.
///
/// Deliberately omits `header`, so the frontend parses `header:""` and matches
/// answers to questions by `question` text alone. The paired
/// [`grok_result_card_output`] uses the SAME empty header. For grok this is exact
/// live↔reload parity (its history parser emits `header:""` too); for codex the
/// reloaded history card (`codex.rs`) does carry the question header, so a
/// multi-question ask shows header tab labels after reload but not live — a
/// cosmetic gap only (single-question asks, the common case, render identically
/// and the answer always shows). Built from the already-clamped [`QuestionSpec`]s
/// so input and output stay in lockstep.
pub fn grok_result_card_input(specs: &[QuestionSpec]) -> Value {
    let questions: Vec<Value> = specs
        .iter()
        .map(|s| {
            serde_json::json!({
                "question": s.question,
                "multiSelect": s.multi_select,
                "options": s.options,
                "allowOther": s.allow_other,
            })
        })
        .collect();
    serde_json::json!({ "questions": questions })
}

/// Build the `raw_output` (`{answers, declined}` envelope) for the in-stream
/// `AskQuestionResultCard` — the codeg-mcp `structuredContent` shape the frontend
/// already parses (`parseAskQuestionOutcome`). Emits `header:""` to match
/// [`grok_result_card_input`] (see its docs). Companion to [`grok_result_card_input`].
pub fn grok_result_card_output(outcome: &QuestionOutcome) -> Value {
    let answers: Vec<Value> = outcome
        .answers
        .iter()
        .map(|a| {
            serde_json::json!({
                "header": "",
                "question": a.question,
                "multi_select": a.multi_select,
                "selected": a.selected,
            })
        })
        .collect();
    serde_json::json!({ "answers": answers, "declined": outcome.declined })
}

/// The hot-swappable feature config read at MCP injection time. Kept tiny and
/// separate from `FeedbackConfig` / `DelegationConfig` so the three features
/// toggle independently — `codeg-mcp` is injected when ANY is enabled, and each
/// tool is listed only when its own feature is on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestionConfig {
    pub enabled: bool,
}

/// Shared, hot-swappable handle to [`QuestionConfig`]. Cloned into
/// `DelegationInjection` (read at injection) and `AppState` (updated on save).
/// Mirrors [`crate::acp::feedback::FeedbackRuntimeConfig`].
#[derive(Clone, Default)]
pub struct QuestionRuntimeConfig {
    inner: Arc<RwLock<QuestionConfig>>,
}

impl QuestionRuntimeConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn snapshot(&self) -> QuestionConfig {
        self.inner.read().await.clone()
    }

    pub async fn set(&self, cfg: QuestionConfig) {
        *self.inner.write().await = cfg;
    }

    /// Convenience read used at MCP injection time.
    pub async fn is_enabled(&self) -> bool {
        self.inner.read().await.enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid_args() -> Value {
        json!({
            "questions": [{
                "question": "Which approach?",
                "header": "Approach",
                "multiSelect": false,
                "options": [
                    { "label": "Incremental", "description": "smaller diffs" },
                    { "label": "Rewrite", "description": "clean slate" }
                ]
            }]
        })
    }

    #[test]
    fn parse_questions_happy_path_mints_ids() {
        let qs = parse_questions(&valid_args()).unwrap();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].question, "Which approach?");
        assert_eq!(qs[0].header, "Approach");
        assert!(!qs[0].multi_select);
        assert_eq!(qs[0].options.len(), 2);
        assert!(!qs[0].id.is_empty());
        assert!(qs[0].allow_other);
    }

    #[test]
    fn question_spec_allow_other_defaults_true_and_round_trips() {
        // A spec stored or sent before the field existed (pending-question
        // snapshots, an older codeg-mcp) must keep offering "Other".
        let legacy: QuestionSpec = serde_json::from_value(json!({
            "id": "q1",
            "question": "Which approach?",
            "header": "Approach",
            "multi_select": false,
            "options": [{ "label": "A", "description": "" }]
        }))
        .unwrap();
        assert!(legacy.allow_other);

        let closed = QuestionSpec {
            allow_other: false,
            ..legacy
        };
        let wire = serde_json::to_value(&closed).unwrap();
        assert_eq!(wire["allow_other"], false);
        let back: QuestionSpec = serde_json::from_value(wire).unwrap();
        assert!(!back.allow_other);
    }

    fn elicitation_raw(props: Value, required: Value) -> Value {
        json!({
            "mode": "form",
            "sessionId": "sess-1",
            "toolCallId": "item-1",
            "requestedSchema": {
                "type": "object",
                "properties": props,
                "required": required,
            },
            "message": "Input requested",
        })
    }

    fn expect_questions(plan: ElicitationPlan) -> ElicitationQuestions {
        match plan {
            ElicitationPlan::Questions(q) => q,
            ElicitationPlan::Approval(_) => panic!("expected a questions plan"),
        }
    }

    #[test]
    fn classify_elicitation_generic_single_question_uses_message() {
        let mut raw = elicitation_raw(
            json!({"delivery": {
                "type": "string", "title": "Delivery",
                "oneOf": [
                    {"const": "safe", "title": "Safe", "description": " Back up first "},
                    {"const": "fast", "title": "Fast", "description": "Deploy immediately"}
                ]
            }}),
            json!(["delivery"]),
        );
        raw["message"] = json!(" How should we deliver the release? ");
        for peer in [ElicitationPeer::Other, ElicitationPeer::OpenCode] {
            let q = expect_questions(classify_elicitation(&raw, peer).unwrap());
            assert_eq!(q.specs.len(), 1);
            assert_eq!(q.specs[0].question, "How should we deliver the release?");
            assert_eq!(q.specs[0].header, "Delivery");
            assert_eq!(q.specs[0].options[0].description, "Back up first");
            assert_eq!(q.specs[0].options[1].description, "Deploy immediately");
            let card = grok_result_card_input(&q.specs);
            assert_eq!(card["questions"][0]["question"], q.specs[0].question);
            assert_eq!(card["questions"][0]["options"], json!(q.specs[0].options));
            let outcome = build_outcome(
                &q.specs,
                &QuestionAnswer {
                    answers: vec![QuestionAnswerItem {
                        question_id: "delivery".into(),
                        labels: vec!["Safe".into()],
                    }],
                    declined: false,
                },
            );
            let response =
                serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap();
            assert_eq!(response["content"], json!({"delivery": "safe"}));
        }
    }

    #[test]
    fn classify_elicitation_message_fallback_precedence_and_bounds() {
        let message = "Which delivery method should we use?";
        for (description, title, message, expected) in [
            (Some(" Field prose "), Some("Delivery"), message, "Field prose"),
            (None, Some("Delivery"), message, message),
            (Some(" \n "), Some("Delivery"), message, message),
            (None, None, message, message),
            (None, Some("Delivery"), "", "Delivery"),
            (None, None, " \n ", "delivery"),
        ] {
            let mut raw = elicitation_raw(
                json!({"delivery": {"type": "string", "title": title, "description": description}}),
                json!([]),
            );
            raw["message"] = json!(message);
            let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
            assert_eq!(q.specs[0].question, expected);
            assert_eq!(
                q.specs[0].header,
                title.unwrap_or(&synthesize_header(expected))
            );
        }
        for extra in [0, 1] {
            let text = "文".repeat(MAX_QUESTION_TEXT_CHARS + extra);
            let title = "题".repeat(MAX_HEADER_CHARS + extra);
            let mut raw = elicitation_raw(
                json!({"delivery": {"type": "string", "title": title,
                    "oneOf": [
                        {"const": "safe", "title": "Safe", "description": format!(" {text} ")},
                        {"const": "fast", "title": "Fast", "description": " \n "}
                    ]}}),
                json!([]),
            );
            raw["message"] = json!(format!(" {text} "));
            let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
            assert_eq!(q.specs[0].question, "文".repeat(MAX_QUESTION_TEXT_CHARS));
            assert_eq!(q.specs[0].header, "题".repeat(MAX_HEADER_CHARS));
            assert_eq!(
                q.specs[0].options[0].description,
                "文".repeat(MAX_QUESTION_TEXT_CHARS)
            );
            assert_eq!(q.specs[0].options[1].description, "");
        }
    }

    #[test]
    fn classify_elicitation_message_fallback_counts_rendered_questions() {
        let mut raw = elicitation_raw(
            json!({
                "delivery": {"type": "string", "title": "Delivery", "enum": ["Safe", "Fast"]},
                "delivery_custom": {"type": "string", "_meta": {"_askUserQuestionCustomAnswer": true}}
            }),
            json!([]),
        );
        raw["message"] = json!("How should we deliver the release?");
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs.len(), 1);
        assert_eq!(q.specs[0].question, "How should we deliver the release?");
        for i in 1..=MAX_QUESTIONS {
            raw["requestedSchema"]["properties"][format!("extra_{i}")] =
                json!({"type": "string", "title": "Another question"});
            let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
            assert_eq!(q.specs.len(), (i + 1).min(MAX_QUESTIONS));
            assert_eq!(q.specs[0].question, "Delivery");
            assert!(q.specs[1..].iter().all(|s| s.question == "Another question"));
        }
    }

    /// deepseek-acp 0.9.0's ask, verbatim off the wire (#1138): the full
    /// question rides only in `message`, the property `title` is a short label,
    /// and every choice carries its own explanation.
    #[test]
    fn classify_elicitation_reads_deepseek_single_question_form() {
        let question = "客户端流水线从 11-11 23:29 被 Windows Update 关机切断，已停 9.5 小时（服务端 queued 0，看门狗报了 176 次不自动拉起）。现在要不要我把它拉起来？";
        let raw = json!({
            "mode": "form",
            "sessionId": "sess-1",
            "message": question,
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "restart": {
                        "type": "string",
                        "title": "流水线",
                        "oneOf": [
                            {
                                "const": "现在拉起来（推荐）",
                                "title": "现在拉起来（推荐）",
                                "description": "跑计划任务 step11-upscale 起 launch_step11.py，不动任何代码/参数，从 batch_6 剩余 52,362 张继续。"
                            },
                            {
                                "const": "先不拉，我自己来",
                                "title": "先不拉，我自己来",
                                "description": "保持停止状态，我不碰客户端。"
                            }
                        ]
                    }
                },
                "required": ["restart"]
            }
        });
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs.len(), 1);
        assert_eq!(q.specs[0].question, question);
        assert_eq!(q.specs[0].header, "流水线");
        assert_eq!(
            q.specs[0].options[0].description,
            "跑计划任务 step11-upscale 起 launch_step11.py，不动任何代码/参数，从 batch_6 剩余 52,362 张继续。"
        );
        assert_eq!(q.specs[0].options[1].description, "保持停止状态，我不碰客户端。");
        assert!(validate_specs(&q.specs).is_ok());
    }

    fn expect_approval(plan: ElicitationPlan) -> ElicitationApproval {
        match plan {
            ElicitationPlan::Approval(a) => a,
            ElicitationPlan::Questions(_) => panic!("expected an approval plan"),
        }
    }

    #[test]
    fn minimax_questionnaire_preserves_ids_and_custom_answers() {
        let raw = json!({"mode":"form", "sessionId":"session-1", "message":"Questions",
        "requestedSchema":{"type":"object","properties":{
            "delivery":{"type":"string","title":"How should we deliver?","description":"Supporting context",
                "oneOf":[{"const":"safe","title":"Safe","description":"Back up first"},{"const":"fast","title":"Fast"}]},
            "delivery__other":{"type":"string","title":"A real collision question"},
            "delivery__other_":{"type":"string","title":"How should we deliver? — Other"},
            "tags":{"type":"array","title":"Which tags?","items":{"anyOf":[{"const":"r","title":"Red"},{"const":"b","title":"Blue","description":"Cool tone"}]}},
            "tags__other":{"type":"string","title":"Which tags? — Other"}
        }}});
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::MiniMax).unwrap());
        assert_eq!(q.specs.len(), 3);
        assert_eq!(q.specs[0].question, "How should we deliver?");
        // MiniMax sends no header and `description` is prose, so the chip is
        // cut from the question rather than from the supporting context.
        assert_eq!(
            q.specs[0].header,
            synthesize_header("How should we deliver?")
        );
        // Each choice's own description reaches the card.
        assert_eq!(q.specs[0].options[0].description, "Back up first");
        assert_eq!(q.specs[0].options[1].description, "");
        assert_eq!(q.specs[2].options[1].description, "Cool tone");
        assert_eq!(q.specs[1].id, "delivery__other");
        // Generic peers keep description as the question and also display
        // each choice's explanation.
        let generic =
            expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(generic.specs[0].question, "Supporting context");
        assert_eq!(generic.specs[0].options[0].description, "Back up first");
        assert_eq!(generic.specs[0].options[1].description, "");
        assert_eq!(
            q.fields[0].other_field_id.as_deref(),
            Some("delivery__other_")
        );
        let outcome = |answers: &[(&str, Vec<&str>)]| QuestionOutcome {
            declined: false,
            answers: answers
                .iter()
                .map(|(id, selected)| {
                    let spec = q.specs.iter().find(|spec| spec.id == *id).unwrap();
                    QuestionAnsweredItem {
                        question: spec.question.clone(),
                        header: spec.header.clone(),
                        multi_select: spec.multi_select,
                        selected: selected.iter().map(|s| s.to_string()).collect(),
                    }
                })
                .collect(),
        };
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &outcome(&[
                    ("delivery", vec!["Safe"]),
                    ("tags", vec!["Red", "Handmade"])
                ])
            ))
            .unwrap(),
            json!({"action":"accept","content":{"delivery":"safe","tags":["r"],"tags__other":"Handmade"}})
        );
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &outcome(&[("delivery", vec!["Custom route"])])
            ))
            .unwrap(),
            json!({"action":"accept","content":{"delivery__other_":"Custom route"}})
        );
        // MiniMax multi-select Other-only preserves the empty main-field array.
        assert!(!q.fields[2].omit_empty_multi_select);
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &outcome(&[("tags", vec!["Handmade only"])])
            ))
            .unwrap(),
            json!({"action":"accept","content":{"tags":[],"tags__other":"Handmade only"}})
        );
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &QuestionOutcome {
                    answers: vec![],
                    declined: true
                }
            ))
            .unwrap(),
            json!({"action":"decline"})
        );
    }

    #[test]
    fn minimax_free_text_without_choices_uses_main_field() {
        let raw = json!({"mode":"form", "sessionId":"session-1", "message":"Question", "requestedSchema":{"type":"object","properties":{
            "name":{"type":"string","title":"Your name?","description":"Full name"}
        }}});
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::MiniMax).unwrap());
        assert_eq!(q.specs[0].question, "Your name?");
        assert!(q.fields[0].other_field_id.is_none());
        let outcome = QuestionOutcome {
            declined: false,
            answers: vec![QuestionAnsweredItem {
                question: q.specs[0].question.clone(),
                header: q.specs[0].header.clone(),
                multi_select: false,
                selected: vec!["Ada".into()],
            }],
        };
        assert_eq!(
            serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap(),
            json!({"action":"accept","content":{"name":"Ada"}})
        );
    }

    fn capture_tracing_warnings<F: FnOnce() -> R, R>(f: F) -> (R, Vec<String>) {
        use std::sync::{Arc, Mutex};
        use tracing::field::{Field, Visit};
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Metadata, Subscriber};

        struct MsgVisitor(String);
        impl Visit for MsgVisitor {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        struct WarnCapture(Arc<Mutex<Vec<String>>>);
        impl Subscriber for WarnCapture {
            fn enabled(&self, meta: &Metadata<'_>) -> bool {
                *meta.level() <= tracing::Level::WARN
            }
            fn new_span(&self, _: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                if *event.metadata().level() <= tracing::Level::WARN {
                    let mut v = MsgVisitor(String::new());
                    event.record(&mut v);
                    self.0.lock().unwrap().push(v.0);
                }
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }

        let captured = Arc::new(Mutex::new(Vec::new()));
        let sub = WarnCapture(Arc::clone(&captured));
        let out = tracing::subscriber::with_default(sub, f);
        let warns = captured.lock().unwrap().clone();
        (out, warns)
    }

    /// Live `agy acp` 1.6.1 `ask_question` wire shape: flattened sessionId /
    /// toolCallId, boilerplate message, single-select `oneOf` with
    /// `(Recommended)` label, multi-select `items.anyOf`, and plain-string
    /// `q<n>_other` companions.
    #[test]
    fn antigravity_question_form_and_all_response_mappings() {
        let raw = json!({
            "mode": "form",
            "sessionId": "ses-agy-1",
            "toolCallId": "tc-ask-1",
            "message": "The agent has 2 questions.",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q1": {
                        "type": "string",
                        "title": "Which deployment strategy?",
                        "description": "Select one option or enter a custom answer below.",
                        "oneOf": [
                            {"const": "1", "title": "(Recommended) Alpha"},
                            {"const": "2", "title": "Beta"}
                        ]
                    },
                    "q1_other": {
                        "type": "string",
                        "title": "Other (optional)",
                        "description": "Custom answer for question 1"
                    },
                    "q2": {
                        "type": "array",
                        "title": "Which regions?",
                        "items": {
                            "anyOf": [
                                {"const": "1", "title": "US"},
                                {"const": "2", "title": "EU"},
                                {"const": "3", "title": "APAC"}
                            ]
                        }
                    },
                    "q2_other": {
                        "type": "string",
                        "title": "Other (optional)",
                        "description": "Custom answer for question 2"
                    }
                }
            }
        });
        let q = expect_questions(
            classify_elicitation(&raw, ElicitationPeer::Antigravity).unwrap(),
        );
        assert_eq!(q.tool_call_id.as_deref(), Some("tc-ask-1"));
        assert_eq!(q.specs.len(), 2);
        assert_eq!(q.specs[0].id, "q1");
        assert_eq!(q.specs[0].question, "Which deployment strategy?");
        assert_eq!(
            q.specs[0].header,
            synthesize_header("Which deployment strategy?")
        );
        assert_eq!(q.specs[0].options[0].label, "(Recommended) Alpha");
        assert_eq!(q.fields[0].other_field_id.as_deref(), Some("q1_other"));
        assert_eq!(q.specs[1].id, "q2");
        assert!(q.specs[1].multi_select);
        assert_eq!(q.fields[1].other_field_id.as_deref(), Some("q2_other"));
        assert!(q.fields[1].omit_empty_multi_select);

        let outcome = |answers: &[(&str, Vec<&str>)]| QuestionOutcome {
            declined: false,
            answers: answers
                .iter()
                .map(|(id, selected)| {
                    let spec = q.specs.iter().find(|s| s.id == *id).unwrap();
                    QuestionAnsweredItem {
                        question: spec.question.clone(),
                        header: spec.header.clone(),
                        multi_select: spec.multi_select,
                        selected: selected.iter().map(|s| s.to_string()).collect(),
                    }
                })
                .collect(),
        };

        // 1. Single-select option only
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &outcome(&[("q1", vec!["(Recommended) Alpha"])])
            ))
            .unwrap(),
            json!({"action": "accept", "content": {"q1": "1"}})
        );
        // 2. Single-select Other only
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &outcome(&[("q1", vec!["Custom"])])
            ))
            .unwrap(),
            json!({"action": "accept", "content": {"q1_other": "Custom"}})
        );
        // 3. Multi-select options only
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &outcome(&[("q2", vec!["US", "APAC"])])
            ))
            .unwrap(),
            json!({"action": "accept", "content": {"q2": ["1", "3"]}})
        );
        // 4. Multi-select options + Other
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &outcome(&[("q2", vec!["EU", "Extra"])])
            ))
            .unwrap(),
            json!({"action": "accept", "content": {"q2": ["2"], "q2_other": "Extra"}})
        );
        // 5. Multi-select Other only (must omit "q2")
        let multi_other_only = serde_json::to_value(build_elicitation_response(
            &q,
            &outcome(&[("q2", vec!["Only custom"])]),
        ))
        .unwrap();
        assert_eq!(
            multi_other_only,
            json!({"action": "accept", "content": {"q2_other": "Only custom"}})
        );
        assert!(multi_other_only["content"].get("q2").is_none());
        // 6. Decline
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &QuestionOutcome {
                    answers: vec![],
                    declined: true,
                }
            ))
            .unwrap(),
            json!({"action": "decline"})
        );
        // 7. Empty non-declined answer
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &q,
                &QuestionOutcome {
                    answers: vec![],
                    declined: false,
                }
            ))
            .unwrap(),
            json!({"action": "decline"})
        );
    }

    /// Kimi Code's `AskUserQuestion`, verbatim off the wire of 2.12.0.
    fn kimi_form(message: &str, with_other: bool) -> Value {
        let mut raw = json!({
            "sessionId": "session_20805539-1551-4ebd-94bb-f92246e2d39e",
            "toolCallId": "0:toolu_1",
            "mode": "form",
            "message": message,
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "Color",
                        "oneOf": [
                            {"const": "Red", "title": "Red", "description": "warm"},
                            {"const": "Blue", "title": "Blue", "description": "cold"}
                        ]
                    },
                    "q0_other": {
                        "type": "string",
                        "title": "Other",
                        "description": "Type your own answer instead of choosing an option."
                    },
                    "q1": {
                        "type": "array",
                        "title": "Size",
                        "items": {
                            "anyOf": [
                                {"const": "S", "title": "S", "description": "small"},
                                {"const": "L", "title": "L", "description": "large"}
                            ]
                        }
                    },
                    "q1_other": {
                        "type": "string",
                        "title": "Other",
                        "description": "Type your own answer to add to the options you chose."
                    }
                }
            }
        });
        if !with_other {
            let properties = raw["requestedSchema"]["properties"].as_object_mut().unwrap();
            properties.retain(|id, _| !id.ends_with("_other"));
        }
        raw
    }

    #[test]
    fn kimi_questions_come_from_the_message_and_typed_answers_go_to_their_companions() {
        let raw = kimi_form("Which color do you want?\nWhich sizes?", true);
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::KimiCode).unwrap());
        assert_eq!(q.tool_call_id.as_deref(), Some("0:toolu_1"));
        let shown: Vec<_> = q
            .specs
            .iter()
            .map(|s| (s.question.as_str(), s.header.as_str(), s.multi_select, s.allow_other))
            .collect();
        assert_eq!(
            shown,
            [
                ("Which color do you want?", "Color", false, true),
                ("Which sizes?", "Size", true, true),
            ]
        );
        assert_eq!(q.specs[0].options[1].description, "cold");
        assert!(validate_specs(&q.specs).is_ok());

        let answer = |id: usize, selected: &[&str]| QuestionAnsweredItem {
            question: q.specs[id].question.clone(),
            header: q.specs[id].header.clone(),
            multi_select: q.specs[id].multi_select,
            selected: selected.iter().map(|s| s.to_string()).collect(),
        };
        let sent = |answers: Vec<QuestionAnsweredItem>| {
            let outcome = QuestionOutcome {
                declined: false,
                answers,
            };
            serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap()
        };
        assert_eq!(
            sent(vec![answer(0, &["Red"]), answer(1, &["S", "XXL"])]),
            json!({"action": "accept", "content": {"q0": "Red", "q1": ["S"], "q1_other": "XXL"}})
        );
        assert_eq!(
            sent(vec![answer(0, &["Green"]), answer(1, &["Any"])]),
            json!({"action": "accept", "content": {"q0_other": "Green", "q1_other": "Any"}})
        );
    }

    #[test]
    fn a_kimi_form_is_readable_whatever_its_message_and_version() {
        let specs = |raw: &Value| {
            expect_questions(classify_elicitation(raw, ElicitationPeer::KimiCode).unwrap()).specs
        };
        // One of the questions has a line break: which lines are whose isn't
        // told, so each shows them all, under its own header.
        let message = "Which color?\nWhich sizes?\nPick any.";
        let mut form = kimi_form(message, true);
        let unclear = specs(&form);
        assert_eq!(unclear[0].question, format!("(1/2) {message}"));
        assert_eq!(unclear[0].header, "Color");
        assert_eq!(unclear[1].question, format!("(2/2) {message}"));
        assert_eq!(unclear[1].header, "Size");
        // Nor do two that only a space tells apart share a text.
        let alike = specs(&kimi_form("Which one?\n Which one?", true));
        assert_eq!(alike[0].question, "(1/2) Which one?\n Which one?");
        assert_eq!(alike[1].question, "(2/2) Which one?\n Which one?");
        // Under one header the two are still apart, and so are their answers.
        form["requestedSchema"]["properties"]["q0"]["title"] = json!("Size");
        let q = expect_questions(classify_elicitation(&form, ElicitationPeer::KimiCode).unwrap());
        let outcome = QuestionOutcome {
            declined: false,
            answers: vec![QuestionAnsweredItem {
                question: q.specs[1].question.clone(),
                header: q.specs[1].header.clone(),
                multi_select: true,
                selected: vec!["L".to_string()],
            }],
        };
        assert_eq!(
            serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap(),
            json!({"action": "accept", "content": {"q1": ["L"]}})
        );

        // A question alone keeps its line breaks, and one without a header
        // comes with itself as the title.
        let mut alone = kimi_form("Which color?\nPick one.", true);
        let properties = alone["requestedSchema"]["properties"].as_object_mut().unwrap();
        properties.remove("q1");
        properties.remove("q1_other");
        properties["q0"]["title"] = json!("Which color?\nPick one.");
        let alone = specs(&alone);
        assert_eq!(alone.len(), 1);
        assert_eq!(alone[0].question, "Which color?\nPick one.");
        assert_eq!(alone[0].header, synthesize_header("Which color?\nPick one."));

        // Before 2.12.0 there is nowhere to send a typed answer.
        let older = specs(&kimi_form("Which color?\nWhich sizes?", false));
        assert_eq!(older.len(), 2);
        assert!(older.iter().all(|spec| !spec.allow_other));
    }

    #[test]
    fn antigravity_single_question_does_not_overwrite_title_with_boilerplate_message() {
        let raw = json!({
            "mode": "form",
            "sessionId": "ses-agy-1",
            "toolCallId": "tc-single",
            "message": "The agent has 1 question.",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q1": {
                        "type": "string",
                        "title": "Proceed with migration?",
                        "oneOf": [
                            {"const": "1", "title": "Yes"},
                            {"const": "2", "title": "No"}
                        ]
                    },
                    "q1_other": {"type": "string", "title": "Other"}
                }
            }
        });
        let q = expect_questions(
            classify_elicitation(&raw, ElicitationPeer::Antigravity).unwrap(),
        );
        assert_eq!(q.specs.len(), 1);
        assert_eq!(q.specs[0].question, "Proceed with migration?");
        assert_ne!(q.specs[0].question, "The agent has 1 question.");
    }

    #[test]
    fn antigravity_numeric_ordering_companion_cap_and_edge_cases() {
        // Every question up to the form cap is asked, in numeric order (not q1,
        // q10, q11, q2, ...); only what lies past the cap is dropped.
        let mut props = serde_json::Map::new();
        for i in 1..=MAX_FORM_QUESTIONS + 1 {
            props.insert(
                format!("q{i}"),
                json!({
                    "type": "string",
                    "title": format!("Question {i}?"),
                    "oneOf": [{"const": "1", "title": "A"}, {"const": "2", "title": "B"}]
                }),
            );
            props.insert(
                format!("q{i}_other"),
                json!({"type": "string", "title": "Other"}),
            );
        }
        let raw_many = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "Many",
            "requestedSchema": {"type": "object", "properties": props}
        });
        let (res, warns) = capture_tracing_warnings(|| {
            classify_elicitation(&raw_many, ElicitationPeer::Antigravity).unwrap()
        });
        let q = expect_questions(res);
        let ids: Vec<&str> = q.specs.iter().map(|s| s.id.as_str()).collect();
        let expected: Vec<String> = (1..=MAX_FORM_QUESTIONS).map(|i| format!("q{i}")).collect();
        assert_eq!(ids, expected);
        assert!(validate_specs(&q.specs).is_ok(), "the ask must register");
        assert!(warns.iter().any(|w| w.contains("dropping question(s)")));

        // Exactly the cap plus the last question's companion: NO false
        // truncation warning.
        let mut props_max = serde_json::Map::new();
        for i in 1..=MAX_FORM_QUESTIONS {
            props_max.insert(
                format!("q{i}"),
                json!({
                    "type": "string",
                    "title": format!("Question {i}?"),
                    "oneOf": [{"const": "1", "title": "A"}]
                }),
            );
            props_max.insert(
                format!("q{i}_other"),
                json!({"type": "string", "title": "Other"}),
            );
        }
        let raw_max = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "Max",
            "requestedSchema": {"type": "object", "properties": props_max}
        });
        let (res_max, warns_max) = capture_tracing_warnings(|| {
            classify_elicitation(&raw_max, ElicitationPeer::Antigravity).unwrap()
        });
        let q_max = expect_questions(res_max);
        assert_eq!(q_max.specs.len(), MAX_FORM_QUESTIONS);
        assert_eq!(
            q_max.fields.last().unwrap().other_field_id,
            Some(format!("q{MAX_FORM_QUESTIONS}_other"))
        );
        assert!(
            warns_max.is_empty(),
            "unexpected warnings on a full set + companions: {warns_max:?}"
        );

        // Options past the tool's four are all offered and answerable;
        // duplicate/whitespace labels are deduped.
        let raw_opts = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "Opts",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q1": {
                        "type": "string",
                        "title": "Many options?",
                        "oneOf": [
                            {"const": "1", "title": " One "},
                            {"const": "1d", "title": "One"},
                            {"const": "   ", "title": "   "},
                            {"const": "2", "title": "Two"},
                            {"const": "3", "title": "Three"},
                            {"const": "4", "title": "Four"},
                            {"const": "5", "title": "Five"}
                        ]
                    },
                    "q1_other": {"type": "string", "title": "Other"}
                }
            }
        });
        let (res_opts, warns_opts) = capture_tracing_warnings(|| {
            classify_elicitation(&raw_opts, ElicitationPeer::Antigravity).unwrap()
        });
        let qo = expect_questions(res_opts);
        let labels: Vec<&str> = qo.specs[0].options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, vec!["One", "Two", "Three", "Four", "Five"]);
        assert!(warns_opts.is_empty(), "{warns_opts:?}");
        assert!(validate_specs(&qo.specs).is_ok(), "the ask must register");
        assert_eq!(
            serde_json::to_value(build_elicitation_response(
                &qo,
                &QuestionOutcome {
                    declined: false,
                    answers: vec![QuestionAnsweredItem {
                        question: qo.specs[0].question.clone(),
                        header: qo.specs[0].header.clone(),
                        multi_select: false,
                        selected: vec!["Five".into()],
                    }],
                }
            ))
            .unwrap(),
            json!({"action": "accept", "content": {"q1": "5"}})
        );
        // Another peer's form keeps the tool's cap.
        let (res_capped, warns_capped) = capture_tracing_warnings(|| {
            classify_elicitation(&raw_opts, ElicitationPeer::Other).unwrap()
        });
        assert_eq!(expect_questions(res_capped).specs[0].options.len(), MAX_OPTIONS);
        assert!(
            warns_capped.iter().any(|w| w.contains("dropping option(s)")),
            "{warns_capped:?}"
        );

        // A pathological list is still bounded.
        let long: Vec<_> = (1..=MAX_FORM_OPTIONS + 1)
            .map(|i| json!({"const": i.to_string(), "title": format!("Option {i}")}))
            .collect();
        let raw_long = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "Long",
            "requestedSchema": {
                "type": "object",
                "properties": {"q1": {"type": "string", "title": "Long?", "oneOf": long}}
            }
        });
        let (res_long, warns_long) = capture_tracing_warnings(|| {
            classify_elicitation(&raw_long, ElicitationPeer::Antigravity).unwrap()
        });
        let ql = expect_questions(res_long);
        assert_eq!(ql.specs[0].options.len(), MAX_FORM_OPTIONS);
        assert!(validate_specs(&ql.specs).is_ok());
        assert!(
            warns_long.iter().any(|w| w.contains("dropping option(s)")),
            "{warns_long:?}"
        );

        // 0-option plain string q1 keeps other_field_id: None and does not swallow q1_other.
        let raw_free_text = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "Edge",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q1": {"type": "string", "title": "Free text?"},
                    "q1_other": {"type": "string", "title": "Not a companion"},
                    "q2_other": {"type": "string", "title": "Standalone"}
                }
            }
        });
        let qe = expect_questions(
            classify_elicitation(&raw_free_text, ElicitationPeer::Antigravity).unwrap(),
        );
        assert_eq!(qe.specs.len(), 3);
        assert!(qe.specs[0].options.is_empty());
        assert!(qe.fields[0].other_field_id.is_none());
        let edge_ids: Vec<&str> = qe.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(edge_ids, vec!["q1", "q1_other", "q2_other"]);

        // Non-q<n> fields (foo + foo_other) are never stripped; 1-option choice works.
        let raw_non_q = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "NonQ",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "foo": {
                        "type": "string",
                        "title": "Non-q field?",
                        "oneOf": [{"const": "a", "title": "A"}]
                    },
                    "foo_other": {"type": "string", "title": "Real foo_other"}
                }
            }
        });
        let qn = expect_questions(
            classify_elicitation(&raw_non_q, ElicitationPeer::Antigravity).unwrap(),
        );
        assert_eq!(qn.specs.len(), 2);
        assert_eq!(qn.specs[0].options.len(), 1);
        assert!(qn.fields[0].other_field_id.is_none());
        let nq_ids: Vec<&str> = qn.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(nq_ids, vec!["foo", "foo_other"]);
        // Other peer leaves Antigravity q<n>_other untouched.
        let raw_other_peer = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "Other",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q1": {
                        "type": "string",
                        "title": "Pick",
                        "description": "Pick one?",
                        "oneOf": [{"const": "1", "title": "One"}]
                    },
                    "q1_other": {"type": "string", "title": "Other"}
                }
            }
        });
        let other = expect_questions(
            classify_elicitation(&raw_other_peer, ElicitationPeer::Other).unwrap(),
        );
        assert_eq!(other.specs.len(), 2);
        assert_eq!(other.specs[0].question, "Pick one?");

        // Plain multi-select fields without an Antigravity q<n>_other companion
        // keep omit_empty_multi_select == false and preserve `[]` on empty selections.
        let raw_plain_multi = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "PlainMulti",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "tags": {
                        "type": "array",
                        "title": "Pick tags?",
                        "items": {"anyOf": [{"const": "a", "title": "A"}, {"const": "b", "title": "B"}]}
                    }
                }
            }
        });
        for peer in [ElicitationPeer::Antigravity, ElicitationPeer::Other] {
            let qp = expect_questions(classify_elicitation(&raw_plain_multi, peer).unwrap());
            assert!(!qp.fields[0].omit_empty_multi_select);
            assert_eq!(
                serde_json::to_value(build_elicitation_response(
                    &qp,
                    &QuestionOutcome {
                        declined: false,
                        answers: vec![QuestionAnsweredItem {
                            question: qp.specs[0].question.clone(),
                            header: qp.specs[0].header.clone(),
                            multi_select: true,
                            selected: vec![],
                        }],
                    }
                ))
                .unwrap(),
                json!({"action": "accept", "content": {"tags": []}})
            );
        }
        assert!(other.fields[0].other_field_id.is_none());

        // Choice-typed q1_other is NOT treated as a companion.
        let raw_choice_other = json!({
            "mode": "form",
            "sessionId": "s",
            "message": "Choice other",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q1": {
                        "type": "string",
                        "title": "Pick",
                        "oneOf": [{"const": "1", "title": "One"}]
                    },
                    "q1_other": {
                        "type": "string",
                        "title": "Choice not companion",
                        "oneOf": [{"const": "x", "title": "X"}]
                    }
                }
            }
        });
        let qco = expect_questions(
            classify_elicitation(&raw_choice_other, ElicitationPeer::Antigravity).unwrap(),
        );
        assert_eq!(qco.specs.len(), 2);
        assert!(qco.fields[0].other_field_id.is_none());
    }

    /// OpenCode 2.2.0's `question` tool, as its bridge elicits it (live
    /// capture): a `q<n>` select per question beside a `q<n>_custom` text
    /// companion, scoped to the streamed tool call.
    fn opencode_question_raw() -> Value {
        json!({
            "mode": "form",
            "sessionId": "ses_e826307d6ffepX5ltg2opas3fw",
            "toolCallId": "call_main_11_15",
            "message": "Questions",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "Color",
                        "description": "Which color do you prefer?",
                        "oneOf": [
                            {"const": "Red", "title": "Red", "description": "Warm"},
                            {"const": "Blue", "title": "Blue", "description": "Cool"},
                        ],
                    },
                    "q0_custom": {
                        "type": "string",
                        "title": "Color (other)",
                        "description": "Type your own answer",
                    },
                },
                "required": [],
            },
        })
    }

    #[test]
    fn classify_elicitation_reads_opencode_question_form() {
        let raw = opencode_question_raw();
        assert!(is_opencode_question_form(&raw));
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::OpenCode).unwrap());
        // The companion is the card's own "Other" input, not a question.
        assert_eq!(q.specs.len(), 1, "{:?}", q.specs);
        let spec = &q.specs[0];
        assert_eq!(spec.id, "q0");
        assert_eq!(spec.header, "Color");
        assert_eq!(spec.question, "Which color do you prefer?");
        assert!(!spec.multi_select);
        let labels: Vec<_> = spec.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Red", "Blue"]);
        assert_eq!(q.tool_call_id.as_deref(), Some("call_main_11_15"));

        // A typed answer rides under the select field itself, which OpenCode
        // takes as the user's own answer (its question fields are `custom`).
        let outcome = QuestionOutcome {
            answers: vec![QuestionAnsweredItem {
                question: "Which color do you prefer?".to_string(),
                header: "Color".to_string(),
                multi_select: false,
                selected: vec!["Teal".to_string()],
            }],
            declined: false,
        };
        assert_eq!(
            serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap(),
            json!({"action": "accept", "content": {"q0": "Teal"}})
        );

        // The name alone is no companion on another connection.
        let generic = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(generic.specs.len(), 2);
    }

    #[test]
    fn opencode_multi_select_question_keeps_its_companion_hidden() {
        let raw = json!({
            "mode": "form",
            "sessionId": "ses_1",
            "toolCallId": "call_1",
            "message": "Questions",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "array",
                        "title": "Integrations",
                        "description": "Pick the integrations",
                        "items": {"anyOf": [
                            {"const": "GitHub", "title": "GitHub"},
                            {"const": "Slack", "title": "Slack"},
                        ]},
                        "minItems": 1,
                    },
                    "q0_custom": {
                        "type": "string",
                        "title": "Integrations (other)",
                        "description": "Add your own answer",
                    },
                },
                "required": ["q0"],
            },
        });
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::OpenCode).unwrap());
        assert_eq!(q.specs.len(), 1);
        assert!(q.specs[0].multi_select);
    }

    /// OpenCode's other form, the web-search provider choice, is not a
    /// question form (`core/src/tool/plugin/websearch.ts`).
    #[test]
    fn opencode_websearch_form_is_not_a_question_form() {
        let raw = json!({
            "mode": "form",
            "sessionId": "ses_1",
            "message": "Web Search",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "choice": {
                        "type": "string",
                        "description": "Allow OpenCode to search the web for up-to-date information?",
                        "oneOf": [
                            {"const": "allow", "title": "Allow search via Exa"},
                            {"const": "disable", "title": "Disable web search"},
                        ],
                    },
                },
                "required": ["choice"],
            },
        });
        assert!(!is_opencode_question_form(&raw));
        assert!(!is_opencode_question_form(&json!({"requestedSchema": {"properties": {}}})));
        assert!(!is_opencode_question_form(&json!({
            "requestedSchema": {"properties": {"q0_custom": {"type": "string"}}}
        })));
    }

    /// An answer with nothing in it: OpenCode tells the model "Unanswered" and
    /// goes on, where a decline would end the turn as a dismissal.
    #[test]
    fn unanswered_response_accepts_with_no_content() {
        assert_eq!(
            serde_json::to_value(elicitation_unanswered_response()).unwrap(),
            json!({"action": "accept"})
        );
    }

    #[test]
    fn classify_elicitation_single_select_maps_options_and_id() {
        let raw = elicitation_raw(
            json!({
                "q1": {
                    "type": "string",
                    "title": "Approach",
                    "description": "Which approach?",
                    "oneOf": [
                        {"const": "Incremental", "title": "Incremental"},
                        {"const": "Rewrite", "title": "Rewrite"}
                    ]
                }
            }),
            json!(["q1"]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs.len(), 1);
        assert_eq!(q.specs[0].id, "q1", "property key becomes the spec id");
        assert_eq!(q.specs[0].question, "Which approach?");
        assert_eq!(q.specs[0].header, "Approach");
        assert!(!q.specs[0].multi_select);
        assert!(!q.specs[0].is_secret);
        let labels: Vec<_> = q.specs[0].options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Incremental", "Rewrite"]);
        assert_eq!(q.fields[0].kind, ElicitationFieldKind::Text);
        // The elicitation's toolCallId rides along so the connection handler can
        // key the synthesized in-stream result card to it (see the fn docs).
        assert_eq!(
            q.tool_call_id.as_deref(),
            Some("item-1"),
            "carries the elicitation toolCallId for the synthesized card"
        );
    }

    /// qodercli 1.1.67's native `AskUserQuestion` form, verbatim off the wire
    /// (raw ACP probe, 2026-10-10): the question prose — with qoder's own
    /// option explanations appended — is in `description`, the short header in
    /// `title`, choices are `oneOf` const/title pairs, and the scope is
    /// flattened top-level (`sessionId` + `toolCallId`). The crate's flatten
    /// lands that in `ElicitationSessionScope`, so the toolCallId is read like
    /// any form's: it names the `Ask user` `tool_call` qoder streams just
    /// before the elicitation, which is why the handler synthesizes no card
    /// for qoder (see `handle_elicitation_request`).
    #[test]
    fn classify_elicitation_reads_qoder_ask_user_question_form() {
        let raw = serde_json::json!({
            "mode": "form",
            "sessionId": "8c706dde-7ac9-4ac9-824d-29ec8179d734",
            "toolCallId": "call_d341dc678fad4b7a8ea5f42e",
            "message": "Answer Questions",
            "requestedSchema": {
                "type": "object",
                "title": "Answer Questions",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "选择",
                        "description": "选 A 还是 B？\nA: 选择 A 选项。\nB: 选择 B 选项。",
                        "oneOf": [
                            {"const": "A", "title": "A"},
                            {"const": "B", "title": "B"}
                        ]
                    }
                },
                "required": ["q0"]
            },
            "_meta": {"qoder": {"toolName": "AskUserQuestion"}}
        });
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs.len(), 1);
        assert_eq!(q.specs[0].id, "q0", "property key becomes the spec id");
        assert_eq!(
            q.specs[0].question,
            "选 A 还是 B？\nA: 选择 A 选项。\nB: 选择 B 选项。"
        );
        assert_eq!(q.specs[0].header, "选择");
        assert!(!q.specs[0].multi_select);
        let labels: Vec<_> = q.specs[0]
            .options
            .iter()
            .map(|o| o.label.as_str())
            .collect();
        assert_eq!(labels, ["A", "B"]);
        assert_eq!(q.fields[0].kind, ElicitationFieldKind::Text);
        assert_eq!(
            q.tool_call_id.as_deref(),
            Some("call_d341dc678fad4b7a8ea5f42e"),
            "the flattened scope's toolCallId is read"
        );
    }

    /// A generic MCP server's form keeps
    /// the JSON Schema reading: `description` is the prose, `title` the short
    /// label.
    #[test]
    fn classify_elicitation_generic_mcp_form_keeps_description_as_the_question() {
        let raw = elicitation_raw(
            json!({
                "port": {
                    "type": "integer",
                    "title": "Port",
                    "description": "Which port should the server listen on?"
                }
            }),
            json!(["port"]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs[0].question, "Which port should the server listen on?");
        assert_eq!(q.specs[0].header, "Port");
    }

    /// A REAL question whose id merely ends in `_note` must render: companions
    /// are matched by marker or by the `__other` name only.
    #[test]
    fn classify_elicitation_keeps_an_unmarked_field_named_note() {
        let raw = elicitation_raw(
            json!({
                "q1": {"type": "string", "title": "Pick one", "enum": ["a", "b"]},
                "release_note": {"type": "string", "title": "Release note"}
            }),
            json!([]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        let ids: Vec<_> = q.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["q1", "release_note"]);
    }

    #[test]
    fn classify_elicitation_free_text_renders_and_skips_other_companion() {
        // A free-text question (no options) renders as a 0-option spec (the
        // card shows its always-present "Other" input); the synthetic
        // `__other` companion (any digit-suffixed collision variant too) is
        // skipped.
        let raw = elicitation_raw(
            json!({
                "q1": {"type": "string", "title": "Name", "description": "Your name?"},
                "q1__other": {"type": "string", "title": "Other"},
                "q1__other1": {"type": "string", "title": "Other"}
            }),
            json!([]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs.len(), 1);
        assert_eq!(q.specs[0].id, "q1");
        assert!(q.specs[0].options.is_empty(), "free text has no options");
        assert!(validate_specs(&q.specs).is_ok(), "0-option specs register");

        // The typed answer rides the main field verbatim.
        let answer = QuestionAnswer {
            answers: vec![QuestionAnswerItem {
                question_id: "q1".into(),
                labels: vec!["Ada Lovelace".into()],
            }],
            declined: false,
        };
        let outcome = build_outcome(&q.specs, &answer);
        let v = serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap();
        assert_eq!(v["action"], "accept");
        assert_eq!(v["content"]["q1"], "Ada Lovelace");
    }

    /// The form Factory Droid 1.17.0 builds for its `AskUser` tool: four
    /// questions, the most it asks, the third multi-select.
    fn droid_ask_user_raw() -> Value {
        let mut properties = serde_json::Map::new();
        for n in 1..=4 {
            let choices = json!([
                {"const": "option_0", "title": format!("First {n}"), "description": "Why first."},
                {"const": "option_1", "title": format!("Second {n}")},
                {"const": "option_2", "title": format!("Third {n}")},
                {"const": "option_3", "title": format!("Fourth {n}")},
                {"const": "other", "title": "Other answer"},
            ]);
            let mut field = json!({
                "type": "string",
                "title": format!("Topic {n}"),
                "description": format!("Question {n}?"),
            });
            if n == 3 {
                field["type"] = json!("array");
                field["items"] = json!({"anyOf": choices});
                field["minItems"] = json!(1);
                field["uniqueItems"] = json!(true);
            } else {
                field["oneOf"] = choices;
            }
            properties.insert(format!("question_{n}"), field);
            properties.insert(
                format!("question_{n}_other"),
                json!({
                    "type": "string",
                    "title": format!("Topic {n}: Other answer"),
                    "description": "Enter your answer here if you select Other answer.",
                }),
            );
        }
        elicitation_raw(
            Value::Object(properties),
            json!(["question_1", "question_2", "question_3", "question_4"]),
        )
    }

    fn answer_all(q: &ElicitationQuestions, selected: [&[&str]; 4]) -> Value {
        let outcome = QuestionOutcome {
            answers: q
                .specs
                .iter()
                .zip(selected)
                .map(|(spec, picks)| QuestionAnsweredItem {
                    question: spec.question.clone(),
                    header: spec.header.clone(),
                    multi_select: spec.multi_select,
                    selected: picks.iter().map(|pick| pick.to_string()).collect(),
                })
                .collect(),
            declined: false,
        };
        serde_json::to_value(build_elicitation_response(q, &outcome)).unwrap()
    }

    #[test]
    fn classify_elicitation_reads_droid_ask_user_form() {
        let q = expect_questions(
            classify_elicitation(&droid_ask_user_raw(), ElicitationPeer::Other).unwrap(),
        );
        // No companion is asked as a question of its own, so none of the four
        // is cut off, and "Other answer" is left to the card's own input.
        let ids: Vec<&str> = q.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["question_1", "question_2", "question_3", "question_4"]);
        for (n, spec) in (1..).zip(&q.specs) {
            assert_eq!(spec.question, format!("Question {n}?"));
            assert_eq!(spec.header, format!("Topic {n}"));
            assert_eq!(spec.multi_select, n == 3);
            assert!(spec.allow_other);
            let labels: Vec<&str> = spec.options.iter().map(|o| o.label.as_str()).collect();
            assert_eq!(
                labels,
                [
                    format!("First {n}"),
                    format!("Second {n}"),
                    format!("Third {n}"),
                    format!("Fourth {n}"),
                ]
            );
        }
        assert_eq!(q.specs[0].options[0].description, "Why first.");
        validate_specs(&q.specs).unwrap();

        // Picked options go back by value, a typed answer as `other` plus its
        // text, beside the options picked with it in a multi-select.
        assert_eq!(
            answer_all(
                &q,
                [&["Second 1"], &["my own"], &["First 3", "extra"], &["Fourth 4"]],
            ),
            json!({"action": "accept", "content": {
                "question_1": "option_1",
                "question_2": "other",
                "question_2_other": "my own",
                "question_3": ["option_0", "other"],
                "question_3_other": "extra",
                "question_4": "option_3",
            }})
        );
        // A multi-select answered in the user's own words alone.
        let own_words = answer_all(&q, [&["First 1"], &["First 2"], &["typed"], &["First 4"]]);
        assert_eq!(own_words["content"]["question_3"], json!(["other"]));
        assert_eq!(own_words["content"]["question_3_other"], "typed");
    }

    #[test]
    fn an_other_field_is_a_companion_only_beside_an_other_option() {
        // `size_other` belongs to no `other` option, and `color_other` is a
        // choice of its own: both stay questions, and `other` stays an option.
        let raw = elicitation_raw(
            json!({
                "color": {"type": "string", "enum": ["red", "other"]},
                "color_other": {"type": "string", "enum": ["a", "b"]},
                "size": {"type": "string", "enum": ["s", "m"]},
                "size_other": {"type": "string"},
            }),
            json!([]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        let ids: Vec<&str> = q.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["color", "color_other", "size", "size_other"]);
        assert_eq!(q.specs[0].options[1].label, "other");
        assert!(q.fields.iter().all(|f| f.other_field_id.is_none() && f.other_option.is_none()));
    }

    #[test]
    fn classify_elicitation_skips_meta_marked_custom_answer_companion() {
        // claude-agent-acp ≥0.64 (#929) names its companion `question_<n>_custom`
        // — the `__other` heuristic misses it — and marks it with the shared,
        // un-namespaced `_meta._askUserQuestionCustomAnswer`. The marker alone
        // must collapse it into the card's built-in "Other" input.
        let raw = elicitation_raw(
            json!({
                "question_0": {
                    "type": "string",
                    "title": "Pick one",
                    "enum": ["a", "b"],
                },
                "question_0_custom": {
                    "type": "string",
                    "title": "Other",
                    "description": "Type your own answer instead.",
                    "_meta": {
                        "_askUserQuestionCustomAnswer": {
                            "questionId": "question_0",
                            "isCustomAnswer": true,
                        }
                    },
                },
            }),
            json!([]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs.len(), 1, "companion must not render as a question");
        assert_eq!(q.specs[0].id, "question_0");
        assert_eq!(q.specs[0].options.len(), 2);
    }

    #[test]
    fn classify_elicitation_keeps_unmarked_free_text_field() {
        // Defense against over-skipping: a plain string field that merely sits
        // next to a select — no marker, no `__other` name — is a real question.
        let raw = elicitation_raw(
            json!({
                "question_0": {"type": "string", "title": "Pick one", "enum": ["a", "b"]},
                "notes": {"type": "string", "title": "Notes"},
                "unmarked_custom": {
                    "type": "string",
                    "title": "Other",
                    "_meta": {"_askUserQuestionCustomAnswer": {"questionId": "question_0"}},
                },
            }),
            json!([]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        let ids: Vec<&str> = q.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["notes", "question_0", "unmarked_custom"],
            "only `isCustomAnswer: true` skips; a marker without it does not"
        );
    }

    /// The AIR `customAnswer` key carries a different value per adapter: codex
    /// 2.1.0 writes a bare `true`, claude 0.82+ `{questionId, isCustomAnswer:
    /// true}`. Either marks the companion.
    #[test]
    fn classify_elicitation_reads_both_air_custom_answer_values() {
        let raw = elicitation_raw(
            json!({
                "q1": {"type": "string", "title": "Pick one", "enum": ["a", "b"]},
                "codex_style": {
                    "type": "string",
                    "title": "Additional answer or note",
                    "_meta": {"jetbrains": {"air": {"version": 1, "customAnswer": true}}}
                },
                "claude_style": {
                    "type": "string",
                    "title": "Other",
                    "_meta": {"jetbrains": {"air": {
                        "version": 1,
                        "customAnswer": {"questionId": "q1", "isCustomAnswer": true}
                    }}}
                },
                "bool_false": {
                    "type": "string",
                    "title": "Kept 1",
                    "_meta": {"jetbrains": {"air": {"version": 1, "customAnswer": false}}}
                },
                "object_false": {
                    "type": "string",
                    "title": "Kept 2",
                    "_meta": {"jetbrains": {"air": {
                        "version": 1,
                        "customAnswer": {"questionId": "q1", "isCustomAnswer": false}
                    }}}
                },
                "string_true": {
                    "type": "string",
                    "title": "Kept 3",
                    "_meta": {"jetbrains": {"air": {"version": 1, "customAnswer": "true"}}}
                }
            }),
            json!(["q1"]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        let ids: Vec<&str> = q.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["bool_false", "object_false", "q1", "string_true"],
            "a bare `true` or `isCustomAnswer: true` skips; nothing else does"
        );
    }

    /// codex-acp 2.1.1 (#577) also writes its bare `true` under the old root
    /// key, the one claude's marker used before it moved under AIR. Read on its
    /// own (no AIR key), it skips the companion like the
    /// object form always did; `false` does not.
    #[test]
    fn classify_elicitation_reads_a_bare_true_under_the_legacy_key() {
        let raw = elicitation_raw(
            json!({
                "q1": {"type": "string", "title": "Pick one", "enum": ["a", "b"]},
                "bare_true": {
                    "type": "string",
                    "title": "Additional answer or note",
                    "_meta": {"_askUserQuestionCustomAnswer": true}
                },
                "object_true": {
                    "type": "string",
                    "title": "Other",
                    "_meta": {"_askUserQuestionCustomAnswer": {
                        "questionId": "q1",
                        "isCustomAnswer": true
                    }}
                },
                "bare_false": {
                    "type": "string",
                    "title": "Kept",
                    "_meta": {"_askUserQuestionCustomAnswer": false}
                }
            }),
            json!(["q1"]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        let ids: Vec<&str> = q.specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["bare_false", "q1"]);
    }

    #[test]
    fn classify_elicitation_multi_select_marks_multi_and_maps_values() {
        let description = "文".repeat(MAX_QUESTION_TEXT_CHARS + 1);
        let raw = elicitation_raw(
            json!({
                "langs": {
                    "type": "array",
                    "title": "Langs",
                    "description": "Pick languages",
                    "items": { "anyOf": [
                        {"const": "rust", "title": "Rust", "description": format!(" {description} ")},
                        {"const": "ts", "title": "TS"}
                    ]}
                }
            }),
            json!([]),
        );
        for peer in [
            ElicitationPeer::Other,
            ElicitationPeer::OpenCode,
            ElicitationPeer::MiniMax,
            ElicitationPeer::Other,
        ] {
            let q = expect_questions(classify_elicitation(&raw, peer).unwrap());
            assert_eq!(q.specs.len(), 1);
            assert!(q.specs[0].multi_select);
            assert_eq!(
                q.specs[0].options[0].description,
                "文".repeat(MAX_QUESTION_TEXT_CHARS)
            );
            assert_eq!(q.specs[0].options[1].description, "");
            // Titles display; consts ride back on accept.
            let labels: Vec<_> = q.specs[0].options.iter().map(|o| o.label.as_str()).collect();
            assert_eq!(labels, ["Rust", "TS"]);
            let answer = QuestionAnswer {
                answers: vec![QuestionAnswerItem {
                    question_id: q.specs[0].id.clone(),
                    labels: vec!["Rust".into(), "TS".into()],
                }],
                declined: false,
            };
            let outcome = build_outcome(&q.specs, &answer);
            let v = serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap();
            assert_eq!(v["content"], json!({"langs": ["rust", "ts"]}));
        }
    }

    #[test]
    fn classify_elicitation_boolean_and_numbers_type_their_answers() {
        let raw = elicitation_raw(
            json!({
                "confirm": {"type": "boolean", "title": "Confirm", "description": "Proceed?"},
                "count": {"type": "integer", "title": "Count", "description": "How many?"},
                "ratio": {"type": "number", "title": "Ratio", "description": "What ratio?"}
            }),
            json!(["confirm"]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs.len(), 3);
        // Booleans render as Yes/No; numbers as free text.
        let confirm = q.specs.iter().position(|s| s.id == "confirm").unwrap();
        let labels: Vec<_> = q.specs[confirm].options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Yes", "No"]);

        let answer = QuestionAnswer {
            answers: vec![
                QuestionAnswerItem {
                    question_id: "confirm".into(),
                    labels: vec!["Yes".into()],
                },
                QuestionAnswerItem {
                    question_id: "count".into(),
                    labels: vec!["42".into()],
                },
                QuestionAnswerItem {
                    question_id: "ratio".into(),
                    labels: vec!["not-a-number".into()],
                },
            ],
            declined: false,
        };
        let outcome = build_outcome(&q.specs, &answer);
        let v = serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap();
        assert_eq!(v["content"]["confirm"], json!(true), "boolean typed");
        assert_eq!(v["content"]["count"], json!(42), "integer typed");
        assert!(
            v["content"].get("ratio").is_none(),
            "unparseable number omitted, not sent mistyped"
        );
    }

    #[test]
    fn classify_elicitation_enum_names_display_title_but_send_const() {
        // Generic MCP `enum` + `enumNames` normalize to oneOf with
        // const ≠ title: display the title, send the const back.
        let raw = elicitation_raw(
            json!({
                "env": {
                    "type": "string",
                    "title": "Env",
                    "description": "Which environment?",
                    "oneOf": [
                        {"const": "prod-eu-1", "title": "Production (EU)"},
                        {"const": "stg-eu-1", "title": "Staging (EU)"}
                    ]
                }
            }),
            json!(["env"]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(q.specs[0].options[0].label, "Production (EU)");
        let answer = QuestionAnswer {
            answers: vec![QuestionAnswerItem {
                question_id: "env".into(),
                labels: vec!["Production (EU)".into()],
            }],
            declined: false,
        };
        let outcome = build_outcome(&q.specs, &answer);
        let v = serde_json::to_value(build_elicitation_response(&q, &outcome)).unwrap();
        assert_eq!(v["content"]["env"], "prod-eu-1");
    }

    #[test]
    fn classify_elicitation_message_only_form_is_accept_decline_confirm() {
        // A non-approval form with nothing to fill in (a bare MCP server
        // confirmation) renders Accept/Decline rather than auto-declining.
        let raw = elicitation_raw(json!({}), json!([]));
        let approval = expect_approval(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        assert_eq!(approval.message, "Input requested");
        let ids: Vec<_> = approval.options.iter().map(|o| o.option_id.as_str()).collect();
        assert_eq!(ids, ["accept", ELICITATION_DECLINE_OPTION_ID]);
    }

    #[test]
    fn elicitation_round_trips_answer_keyed_by_property_id() {
        let raw = elicitation_raw(
            json!({
                "colour": {
                    "type": "string",
                    "title": "Colour",
                    "description": "Pick a colour",
                    "oneOf": [
                        {"const": "Red", "title": "Red"},
                        {"const": "Blue", "title": "Blue"}
                    ]
                }
            }),
            json!(["colour"]),
        );
        let q = expect_questions(classify_elicitation(&raw, ElicitationPeer::Other).unwrap());
        // Simulate the user picking "Blue" through the normal answer path.
        let answer = QuestionAnswer {
            answers: vec![QuestionAnswerItem {
                question_id: "colour".into(),
                labels: vec!["Blue".into()],
            }],
            declined: false,
        };
        let outcome = build_outcome(&q.specs, &answer);
        let resp = build_elicitation_response(&q, &outcome);
        let v = serde_json::to_value(&resp).unwrap();
        assert_eq!(v["action"], "accept");
        // The agent reads the answer back by the schema property id.
        assert_eq!(v["content"]["colour"], "Blue");
    }

    #[test]
    fn build_elicitation_response_declined_maps_to_decline() {
        let outcome = QuestionOutcome {
            answers: vec![],
            declined: true,
        };
        let empty = ElicitationQuestions {
            specs: vec![],
            fields: vec![],
            tool_call_id: None,
        };
        let v = serde_json::to_value(build_elicitation_response(&empty, &outcome)).unwrap();
        assert_eq!(v["action"], "decline");
        let v = serde_json::to_value(elicitation_cancel_response()).unwrap();
        assert_eq!(v["action"], "cancel");
    }

    #[test]
    fn validate_specs_accepts_well_formed_and_rejects_malformed() {
        // What parse_questions mints passes the request-side re-check.
        let good = parse_questions(&valid_args()).unwrap();
        assert!(validate_specs(&good).is_ok());

        // Build a spec with a tunable question, option count, and first-label
        // length so each bound can be tripped independently.
        let spec = |question: &str, options: usize, first_label_len: usize| QuestionSpec {
            id: "q".into(),
            question: question.into(),
            header: "H".into(),
            multi_select: false,
            options: (0..options)
                .map(|i| QuestionOption {
                    label: if first_label_len > 0 && i == 0 {
                        "x".repeat(first_label_len)
                    } else {
                        format!("opt{i}")
                    },
                    description: String::new(),
                })
                .collect(),
            is_secret: false,
            allow_other: true,
        };

        assert!(validate_specs(&[]).is_err(), "empty set");
        assert!(
            validate_specs(&[spec(&"q".repeat(MAX_QUESTION_TEXT_CHARS + 1), 2, 0)]).is_err(),
            "oversized question text"
        );
        assert!(
            validate_specs(&[spec("ok", 0, 0)]).is_ok(),
            "0 options is a legal free-text ask (elicitation / MCP forms)"
        );
        assert!(
            validate_specs(&[spec("ok", MAX_FORM_OPTIONS + 1, 0)]).is_err(),
            "too many options"
        );
        assert!(
            validate_specs(&[spec("ok", 2, MAX_QUESTION_TEXT_CHARS + 1)]).is_err(),
            "oversized option label"
        );
        assert!(validate_specs(&[spec("   ", 2, 0)]).is_err(), "blank question");

        // Duplicate question id across the set (spec() hardcodes id "q") — answer
        // routing + UI state key on id, so duplicates must be rejected.
        assert!(
            validate_specs(&[spec("a", 2, 0), spec("b", 2, 0)]).is_err(),
            "duplicate question id"
        );
        let blank_id = QuestionSpec {
            id: "  ".into(),
            question: "ok".into(),
            header: "H".into(),
            multi_select: false,
            options: vec![
                QuestionOption {
                    label: "a".into(),
                    description: String::new(),
                },
                QuestionOption {
                    label: "b".into(),
                    description: String::new(),
                },
            ],
            is_secret: false,
            allow_other: true,
        };
        assert!(validate_specs(&[blank_id]).is_err(), "blank id");
        // Duplicate option label within one question (parse_questions rejects it).
        let dup_label = QuestionSpec {
            id: "q".into(),
            question: "ok".into(),
            header: "H".into(),
            multi_select: false,
            options: vec![
                QuestionOption {
                    label: "same".into(),
                    description: String::new(),
                },
                QuestionOption {
                    label: " same ".into(),
                    description: String::new(),
                },
            ],
            is_secret: false,
            allow_other: true,
        };
        assert!(
            validate_specs(&[dup_label]).is_err(),
            "duplicate option label (trimmed)"
        );
    }

    #[test]
    fn parse_questions_rejects_empty_and_overlong_sets() {
        assert!(parse_questions(&json!({ "questions": [] })).is_err());
        assert!(parse_questions(&json!({})).is_err());
        let mut many = Vec::new();
        for _ in 0..(MAX_QUESTIONS + 1) {
            many.push(json!({
                "question": "q", "header": "h", "multiSelect": false,
                "options": [{ "label": "a", "description": "" }, { "label": "b", "description": "" }]
            }));
        }
        assert!(parse_questions(&json!({ "questions": many })).is_err());
    }

    #[test]
    fn parse_questions_enforces_option_count_and_header_len() {
        // One option is not a choice.
        let one_opt = json!({ "questions": [{
            "question": "q", "header": "h", "multiSelect": false,
            "options": [{ "label": "only", "description": "" }]
        }] });
        assert!(parse_questions(&one_opt).is_err());
        // Header too long.
        let long_header = json!({ "questions": [{
            "question": "q", "header": "this-header-is-way-too-long", "multiSelect": false,
            "options": [{ "label": "a", "description": "" }, { "label": "b", "description": "" }]
        }] });
        assert!(parse_questions(&long_header).is_err());
    }

    #[test]
    fn build_outcome_maps_labels_by_id_and_drops_unknown() {
        let qs = parse_questions(&valid_args()).unwrap();
        let qid = qs[0].id.clone();
        let answer = QuestionAnswer {
            answers: vec![
                QuestionAnswerItem {
                    question_id: qid,
                    labels: vec!["Incremental".into()],
                },
                QuestionAnswerItem {
                    question_id: "does-not-exist".into(),
                    labels: vec!["ghost".into()],
                },
            ],
            declined: false,
        };
        let outcome = build_outcome(&qs, &answer);
        assert!(!outcome.declined);
        assert_eq!(outcome.answers.len(), 1);
        assert_eq!(outcome.answers[0].question, "Which approach?");
        assert_eq!(outcome.answers[0].selected, vec!["Incremental".to_string()]);
    }

    #[test]
    fn parse_questions_rejects_overlong_option_label() {
        let huge = "x".repeat(MAX_QUESTION_TEXT_CHARS + 1);
        let bad = json!({ "questions": [{
            "question": "q", "header": "h", "multiSelect": false,
            "options": [
                { "label": huge, "description": "" },
                { "label": "B", "description": "" }
            ]
        }] });
        let err = parse_questions(&bad).unwrap_err();
        assert!(err.contains("exceeds"));
    }

    #[test]
    fn build_outcome_caps_multiselect_labels_and_ignores_unknown() {
        // A multi-select question with 2 options: a flood of submitted labels
        // plus a flood of unknown answer items must NOT bloat the outcome.
        let args = json!({ "questions": [{
            "question": "Which modules?", "header": "Scope", "multiSelect": true,
            "options": [
                { "label": "auth", "description": "" },
                { "label": "billing", "description": "" }
            ]
        }] });
        let qs = parse_questions(&args).unwrap();
        let qid = qs[0].id.clone();
        let mut items = vec![QuestionAnswerItem {
            question_id: qid,
            labels: (0..1000).map(|i| format!("l{i}")).collect(),
        }];
        // 10k unknown answer items — must be ignored without growth.
        for i in 0..10_000 {
            items.push(QuestionAnswerItem {
                question_id: format!("ghost-{i}"),
                labels: vec!["x".into()],
            });
        }
        let outcome = build_outcome(&qs, &QuestionAnswer { answers: items, declined: false });
        assert_eq!(outcome.answers.len(), 1);
        // Cap = options.len() + 1 = 3 (every real option plus one "Other"); the
        // FIRST three are kept (early break — labels past the cap and the 10k
        // unknown items are never processed/retained).
        assert_eq!(
            outcome.answers[0].selected,
            vec!["l0".to_string(), "l1".to_string(), "l2".to_string()]
        );
    }

    #[test]
    fn parse_questions_rejects_duplicate_option_labels() {
        let dup = json!({ "questions": [{
            "question": "q", "header": "h", "multiSelect": false,
            "options": [
                { "label": "Same", "description": "a" },
                { "label": "Same", "description": "b" }
            ]
        }] });
        let err = parse_questions(&dup).unwrap_err();
        assert!(err.contains("duplicate"));
    }

    #[test]
    fn build_outcome_normalizes_malformed_answer() {
        // Single-select with two labels + an empty + an oversize one, plus a
        // duplicate answer item and an unknown question id. The endpoint must
        // not trust this; build_outcome sanitizes it.
        let qs = parse_questions(&valid_args()).unwrap();
        let qid = qs[0].id.clone();
        let huge = "x".repeat(MAX_QUESTION_TEXT_CHARS + 50);
        let answer = QuestionAnswer {
            answers: vec![
                QuestionAnswerItem {
                    question_id: qid.clone(),
                    labels: vec!["  ".into(), "Incremental".into(), huge.clone()],
                },
                // Duplicate item for the same question — must be deduped (first wins).
                QuestionAnswerItem {
                    question_id: qid,
                    labels: vec!["Rewrite".into()],
                },
                // Unknown question — dropped.
                QuestionAnswerItem {
                    question_id: "ghost".into(),
                    labels: vec!["x".into()],
                },
            ],
            declined: false,
        };
        let outcome = build_outcome(&qs, &answer);
        assert_eq!(outcome.answers.len(), 1, "deduped + unknown dropped");
        // Single-select: empty trimmed away, then truncated to one → "Incremental".
        assert_eq!(outcome.answers[0].selected, vec!["Incremental".to_string()]);
    }

    #[test]
    fn build_outcome_drops_question_with_only_empty_labels() {
        let qs = parse_questions(&valid_args()).unwrap();
        let outcome = build_outcome(
            &qs,
            &QuestionAnswer {
                answers: vec![QuestionAnswerItem {
                    question_id: qs[0].id.clone(),
                    labels: vec!["   ".into(), "".into()],
                }],
                declined: false,
            },
        );
        assert!(outcome.answers.is_empty());
    }

    #[test]
    fn build_outcome_declined_is_empty() {
        let qs = parse_questions(&valid_args()).unwrap();
        let outcome = build_outcome(
            &qs,
            &QuestionAnswer {
                answers: vec![],
                declined: true,
            },
        );
        assert!(outcome.declined);
        assert!(outcome.answers.is_empty());
    }

    #[tokio::test]
    async fn runtime_config_hot_swaps() {
        let cfg = QuestionRuntimeConfig::new();
        assert!(!cfg.is_enabled().await);
        cfg.set(QuestionConfig { enabled: true }).await;
        assert!(cfg.is_enabled().await);
    }

    fn grok_params(questions: Value) -> Value {
        json!({
            "sessionId": "s-1",
            "toolCallId": "call-1",
            "questions": questions,
            "mode": "default",
        })
    }

    #[test]
    fn parse_grok_ext_maps_shape_and_synthesizes_header() {
        // Grok's wire shape: no `header`, camelCase `multiSelect`.
        let specs = parse_grok_ext_questions(&grok_params(json!([{
            "question": "What is your favorite color?",
            "options": [
                { "label": "Red", "description": "warm" },
                { "label": "Blue", "description": "cool" }
            ],
            "multiSelect": false
        }])))
        .unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].question, "What is your favorite color?");
        assert!(!specs[0].multi_select);
        assert_eq!(specs[0].options.len(), 2);
        // Header is synthesized, non-empty, and within the chip bound.
        assert!(!specs[0].header.is_empty());
        assert!(specs[0].header.chars().count() <= MAX_HEADER_CHARS);
        // Whatever we synthesize MUST satisfy the register-time re-validation,
        // else `register_question` silently declines the whole ask.
        validate_specs(&specs).expect("synthesized specs must pass validate_specs");
    }

    #[test]
    fn parse_grok_ext_clamps_questions_and_options_to_bounds() {
        // 6 questions, each with 6 options — both past codeg's maxima.
        let many: Vec<Value> = (0..6)
            .map(|qi| {
                let opts: Vec<Value> = (0..6)
                    .map(|oi| json!({ "label": format!("q{qi}o{oi}"), "description": "" }))
                    .collect();
                json!({ "question": format!("Question {qi}?"), "options": opts })
            })
            .collect();
        let specs = parse_grok_ext_questions(&grok_params(json!(many))).unwrap();
        assert_eq!(specs.len(), MAX_QUESTIONS, "questions clamped");
        assert!(specs.iter().all(|s| s.options.len() == MAX_OPTIONS), "options clamped");
        validate_specs(&specs).unwrap();
    }

    #[test]
    fn parse_grok_ext_dedups_option_labels() {
        // Duplicate labels would fail validate_specs; we dedup, keeping enough.
        let specs = parse_grok_ext_questions(&grok_params(json!([{
            "question": "Pick one",
            "options": [
                { "label": "A", "description": "" },
                { "label": "A", "description": "dup" },
                { "label": "B", "description": "" }
            ]
        }])))
        .unwrap();
        assert_eq!(specs[0].options.len(), 2);
        validate_specs(&specs).unwrap();
    }

    #[test]
    fn parse_grok_ext_rejects_degenerate_and_malformed() {
        // Fewer than two usable options is not a real choice → fail (grok falls back).
        assert!(parse_grok_ext_questions(&grok_params(json!([{
            "question": "Only one",
            "options": [{ "label": "Solo", "description": "" }]
        }])))
        .is_err());
        // Missing questions array.
        assert!(parse_grok_ext_questions(&json!({ "mode": "default" })).is_err());
        // Empty questions.
        assert!(parse_grok_ext_questions(&grok_params(json!([]))).is_err());
    }

    /// The `toolCall` of a `session/request_permission` captured from a live
    /// pi-acp 0.0.33 run of an extension calling `ctx.ui.select` (#644).
    fn pi_select_tool_call() -> Value {
        json!({
            "toolCallId": "pi-ui-69c549d7-9f79-4de6-a860-7ae4d27553f7",
            "title": "[未提交改动] 当前分支有未提交的 AddIOP.cs 修改；创建热修复分支时应如何处理？",
            "kind": "other",
            "status": "pending",
            "rawInput": {
                "method": "select",
                "title": "[未提交改动] 当前分支有未提交的 AddIOP.cs 修改；创建热修复分支时应如何处理？",
                "options": [
                    "1. 暂存后切分支 (Recommended) — 把当前改动保存到具名 stash",
                    "2. 独立 worktree — 保留当前工作区不动",
                    "3. 携带改动切换 — 直接创建并切换分支",
                    "4. Type something."
                ]
            }
        })
    }

    /// The paired permission `options`, same run.
    fn pi_select_options() -> Vec<(String, String)> {
        [
            "1. 暂存后切分支 (Recommended) — 把当前改动保存到具名 stash",
            "2. 独立 worktree — 保留当前工作区不动",
            "3. 携带改动切换 — 直接创建并切换分支",
            "4. Type something.",
        ]
        .iter()
        .enumerate()
        .map(|(i, name)| (format!("choice-{i}"), (*name).to_string()))
        .collect()
    }

    #[test]
    fn parse_pi_select_ask_maps_captured_wire_shape() {
        let ask = parse_pi_select_ask(&pi_select_tool_call(), &pi_select_options())
            .expect("pi select must be recognized");
        assert_eq!(
            ask.spec.question,
            "[未提交改动] 当前分支有未提交的 AddIOP.cs 修改；创建热修复分支时应如何处理？"
        );
        // `ctx.ui.select` yields one value.
        assert!(!ask.spec.multi_select);
        assert!(!ask.spec.allow_other);
        assert_eq!(ask.spec.options.len(), 4);
        assert_eq!(
            ask.spec.options[0].label,
            "1. 暂存后切分支 (Recommended) — 把当前改动保存到具名 stash"
        );
        // Whatever we synthesize MUST satisfy the register-time re-validation,
        // else `register_question` silently declines the ask and the user is
        // left with the raw approval card.
        validate_specs(std::slice::from_ref(&ask.spec))
            .expect("synthesized spec must pass validate_specs");
        // Labels round-trip to the ids pi replies against.
        assert_eq!(
            ask.option_ids
                .iter()
                .map(|(_, id)| id.as_str())
                .collect::<Vec<_>>(),
            ["choice-0", "choice-1", "choice-2", "choice-3"]
        );
    }

    #[test]
    fn parse_pi_select_ask_declines_what_it_cannot_render_faithfully() {
        let opts = |n: usize| -> Vec<(String, String)> {
            (0..n)
                .map(|i| (format!("choice-{i}"), format!("option {i}")))
                .collect()
        };
        // More options than the card can show: truncating would HIDE choices the
        // user must be able to pick, so keep the approval card (which lists all).
        assert!(parse_pi_select_ask(&pi_select_tool_call(), &opts(MAX_OPTIONS + 1)).is_none());
        assert!(parse_pi_select_ask(&pi_select_tool_call(), &opts(MIN_OPTIONS - 1)).is_none());
        // Duplicate labels: the label is the card's selection identity, so a
        // duplicate could answer pi with the wrong index.
        let dup = vec![
            ("choice-0".to_string(), "Same".to_string()),
            ("choice-1".to_string(), "Same".to_string()),
        ];
        assert!(parse_pi_select_ask(&pi_select_tool_call(), &dup).is_none());
        // Blank label.
        let blank = vec![
            ("choice-0".to_string(), "  ".to_string()),
            ("choice-1".to_string(), "B".to_string()),
        ];
        assert!(parse_pi_select_ask(&pi_select_tool_call(), &blank).is_none());
    }

    #[test]
    fn parse_pi_select_ask_ignores_other_permission_requests() {
        let strip = |f: &str| {
            let mut tc = pi_select_tool_call();
            tc.as_object_mut().unwrap().remove(f);
            tc
        };
        // An ordinary tool approval (claude/codex/pi's own tools) has no pi-ui id.
        let mut edit = pi_select_tool_call();
        edit["toolCallId"] = json!("call_abc");
        assert!(parse_pi_select_ask(&edit, &pi_select_options()).is_none());
        // pi's `confirm` dialog is a real yes/no approval, which the permission
        // card already models (allow_once / reject_once).
        let mut confirm = pi_select_tool_call();
        confirm["rawInput"]["method"] = json!("confirm");
        assert!(parse_pi_select_ask(&confirm, &pi_select_options()).is_none());
        assert!(parse_pi_select_ask(&strip("rawInput"), &pi_select_options()).is_none());
        // Option ids that aren't pi-acp's `choice-<index>`: the reply mapping
        // would be a guess.
        let foreign = vec![
            ("allow".to_string(), "Allow".to_string()),
            ("deny".to_string(), "Deny".to_string()),
        ];
        assert!(parse_pi_select_ask(&pi_select_tool_call(), &foreign).is_none());
    }

    #[test]
    fn is_codeg_ask_tool_name_accepts_every_host_spelling_of_codegs_own_tool() {
        for spelling in [
            // claude-agent-acp: an MCP tool's permission card title IS the
            // raw tool name.
            "mcp__codeg-mcp__ask_user_question",
            "codeg-mcp/ask_user_question",
            "codeg-mcp: ask_user_question",
            "mcp.codeg-mcp.ask_user_question",
            // Hosts that title-case or pad it.
            "  MCP__Codeg-MCP__Ask_User_Question  ",
        ] {
            assert!(
                is_codeg_ask_tool_name(spelling),
                "{spelling} is codeg's own ask tool"
            );
        }
    }

    #[test]
    fn is_codeg_ask_tool_name_rejects_tools_that_are_not_codegs_ask() {
        for other in [
            // A third-party MCP server's similarly named tool: approving it is
            // the user's decision, so the bare suffix must NOT be enough.
            "mcp__other-server__ask_user_question",
            "ask_user_question",
            // grok's NATIVE ask arrives on its own ext channel, never as a
            // permission request — and it is not codeg-mcp's tool either.
            "_x.ai/ask_user_question",
            // Codeg's other companion tools keep their approval gate.
            "mcp__codeg-mcp__delegate_to_agent",
            "mcp__codeg-mcp__check_user_feedback",
            // Right server, right words, wrong tool — the match is anchored at
            // the END so a longer name cannot borrow it.
            "mcp__codeg-mcp__ask_user_question_twice",
            // A third-party server named `mcp` whose tool borrows the whole
            // name: claude-agent-acp 0.109.1+ titles it `<server>: <tool>`.
            "mcp: codeg-mcp__ask_user_question",
            // …and at the start: a server whose name only ends in codeg-mcp
            // is another one, and so is a server `codeg` whose tool is
            // `mcp_ask_user_question`.
            "mcp__other-codeg-mcp__ask_user_question",
            "mcp__codeg__mcp_ask_user_question",
            "",
        ] {
            assert!(
                !is_codeg_ask_tool_name(other),
                "{other} must keep its approval card"
            );
        }
    }

    #[test]
    fn pi_select_option_id_maps_pick_and_cancels_what_pi_cannot_take() {
        let ask = parse_pi_select_ask(&pi_select_tool_call(), &pi_select_options()).unwrap();
        let answered = |labels: Vec<&str>| QuestionOutcome {
            answers: vec![QuestionAnsweredItem {
                question: ask.spec.question.clone(),
                header: ask.spec.header.clone(),
                multi_select: false,
                selected: labels.into_iter().map(str::to_string).collect(),
            }],
            declined: false,
        };
        assert_eq!(
            pi_select_option_id(&answered(vec![&ask.spec.options[1].label]), &ask).as_deref(),
            Some("choice-1")
        );
        // Declined card → cancel, which is what `ctx.ui.select` sees on Escape.
        assert_eq!(
            pi_select_option_id(
                &QuestionOutcome {
                    answers: vec![],
                    declined: true
                },
                &ask
            ),
            None
        );
        // Free text typed into the card's always-present "Other" box has no
        // option id, so pi can only be told the dialog was cancelled.
        assert_eq!(
            pi_select_option_id(&answered(vec!["something else"]), &ask),
            None
        );
        assert_eq!(pi_select_option_id(&answered(vec![]), &ask), None);
    }

    #[test]
    fn build_grok_ext_response_single_select_is_bare_string() {
        let outcome = QuestionOutcome {
            answers: vec![QuestionAnsweredItem {
                question: "What is your favorite color?".into(),
                header: "What is your".into(),
                multi_select: false,
                selected: vec!["Red".into()],
            }],
            declined: false,
        };
        let v = build_grok_ext_response(&outcome);
        assert_eq!(v["outcome"], "accepted");
        // Keyed by question text; single-select value is a bare string.
        assert_eq!(v["answers"]["What is your favorite color?"], json!("Red"));
        assert!(v["partial_answers"].as_object().unwrap().is_empty());
    }

    #[test]
    fn build_grok_ext_response_multi_select_is_array() {
        let outcome = QuestionOutcome {
            answers: vec![QuestionAnsweredItem {
                question: "Which modules?".into(),
                header: "Which module".into(),
                multi_select: true,
                selected: vec!["auth".into(), "billing".into()],
            }],
            declined: false,
        };
        let v = build_grok_ext_response(&outcome);
        assert_eq!(v["outcome"], "accepted");
        assert_eq!(v["answers"]["Which modules?"], json!(["auth", "billing"]));
    }

    #[test]
    fn build_grok_ext_response_declined_is_skip_interview() {
        let outcome = QuestionOutcome {
            answers: vec![],
            declined: true,
        };
        assert_eq!(build_grok_ext_response(&outcome), json!({ "outcome": "skip_interview" }));
        assert_eq!(grok_ext_skip_response(), json!({ "outcome": "skip_interview" }));
    }

    #[test]
    fn grok_result_card_input_omits_header_and_keeps_shape() {
        // Built from parsed specs (which DO carry a synthesized header) — the card
        // input must nonetheless drop it, so the frontend parses `header:""`.
        let specs = parse_grok_ext_questions(&grok_params(json!([{
            "question": "Which colors?",
            "options": [
                { "label": "Red", "description": "warm" },
                { "label": "Green", "description": "cool" }
            ],
            "multiSelect": true
        }])))
        .unwrap();
        let input = grok_result_card_input(&specs);
        let q = &input["questions"][0];
        assert_eq!(q["question"], "Which colors?");
        assert_eq!(q["multiSelect"], true);
        assert_eq!(q["options"][0]["label"], "Red");
        // No header field is serialized (the frontend reads it as "").
        assert!(q.get("header").is_none(), "input must not carry a header");
        assert_eq!(q["allowOther"], true);
    }

    #[test]
    fn grok_result_card_input_carries_allow_other_false_for_native_bridges() {
        // pi and Antigravity reuse this card input for their answered capsule;
        // the history card must hide "Other" just like the live one did.
        let ask = parse_pi_select_ask(&pi_select_tool_call(), &pi_select_options()).unwrap();
        let input = grok_result_card_input(std::slice::from_ref(&ask.spec));
        assert_eq!(input["questions"][0]["allowOther"], false);
    }

    #[test]
    fn grok_result_card_output_single_select_empty_header() {
        let outcome = QuestionOutcome {
            answers: vec![QuestionAnsweredItem {
                question: "你更喜欢哪种演示方式？".into(),
                header: "你更喜欢哪种".into(), // synthesized upstream; must be dropped here
                multi_select: false,
                selected: vec!["随便看看".into()],
            }],
            declined: false,
        };
        let out = grok_result_card_output(&outcome);
        assert_eq!(out["declined"], false);
        let a = &out["answers"][0];
        // Header is forced empty to align with the header-less card input.
        assert_eq!(a["header"], "");
        assert_eq!(a["question"], "你更喜欢哪种演示方式？");
        assert_eq!(a["selected"], json!(["随便看看"]));
    }

    #[test]
    fn grok_result_card_output_multi_and_declined() {
        let multi = QuestionOutcome {
            answers: vec![QuestionAnsweredItem {
                question: "Which colors?".into(),
                header: "Which colors".into(),
                multi_select: true,
                selected: vec!["Red".into(), "Green".into()],
            }],
            declined: false,
        };
        assert_eq!(
            grok_result_card_output(&multi)["answers"][0]["selected"],
            json!(["Red", "Green"])
        );
        let declined = QuestionOutcome {
            answers: vec![],
            declined: true,
        };
        let out = grok_result_card_output(&declined);
        assert_eq!(out["declined"], true);
        assert_eq!(out["answers"], json!([]));
    }

    #[test]
    fn grok_result_card_input_output_question_texts_align() {
        // The frontend matches answers to questions by (header, question); with
        // header empty on both sides, the question text must match verbatim so the
        // capsule shows the pick rather than "未选择". `build_outcome` copies the
        // spec's question into the answer, so a full round trip stays aligned.
        let specs = parse_grok_ext_questions(&grok_params(json!([{
            "question": "Pick one",
            "options": [
                { "label": "A", "description": "" },
                { "label": "B", "description": "" }
            ]
        }])))
        .unwrap();
        let outcome = build_outcome(
            &specs,
            &QuestionAnswer {
                answers: vec![QuestionAnswerItem {
                    question_id: specs[0].id.clone(),
                    labels: vec!["A".into()],
                }],
                declined: false,
            },
        );
        let input = grok_result_card_input(&specs);
        let output = grok_result_card_output(&outcome);
        assert_eq!(input["questions"][0]["question"], output["answers"][0]["question"]);
        assert_eq!(output["answers"][0]["header"], "");
    }
    fn antigravity_interaction() -> Value {
        json!({
            "toolCallId": "interaction_396e46cc",
            "status": "pending",
            "title": "关于接下来的开发工作，您希望优先聚焦于哪个核心方向？",
            "rawInput": {},
            "kind": "other"
        })
    }

    fn antigravity_choices() -> Vec<(String, String)> {
        vec![
            ("opaque-first".into(), "后端开发".into()),
            ("opaque-second".into(), "前端开发".into()),
        ]
    }

    #[test]
    fn antigravity_live_interaction_is_recognized() {
        let ask = parse_antigravity_ask(&antigravity_interaction(), &antigravity_choices())
            .expect("实测交互格式应转换为问题卡片");
        assert_eq!(ask.spec.options[1].label, "前端开发");
        assert!(!ask.spec.multi_select);
        assert!(!ask.spec.allow_other);
        assert_eq!(ask.option_ids[1].1, "opaque-second");

        let mut no_kind = antigravity_interaction();
        no_kind.as_object_mut().unwrap().remove("kind");
        let ask_no_kind = parse_antigravity_ask(&no_kind, &antigravity_choices())
            .expect("实测 antigravity-acp 1.4.1 省略 kind 字段亦应正确识别为问题卡片");
        assert_eq!(ask_no_kind.spec.options[1].label, "前端开发");
        assert!(!ask_no_kind.spec.allow_other);
    }

    #[test]
    fn antigravity_answer_preserves_second_option_and_decline() {
        let ask =
            parse_antigravity_ask(&antigravity_interaction(), &antigravity_choices()).unwrap();
        let mut outcome = QuestionOutcome {
            answers: vec![QuestionAnsweredItem {
                question: ask.spec.question.clone(),
                header: ask.spec.header.clone(),
                multi_select: false,
                selected: vec!["前端开发".into()],
            }],
            declined: false,
        };
        assert_eq!(
            antigravity_option_id(&outcome, &ask).as_deref(),
            Some("opaque-second")
        );
        outcome.declined = true;
        assert_eq!(antigravity_option_id(&outcome, &ask), None);
        outcome.declined = false;
        outcome.answers[0].selected = vec!["自由文本".into()];
        assert_eq!(antigravity_option_id(&outcome, &ask), None);
        outcome.answers[0].selected = vec!["后端开发".into(), "前端开发".into()];
        assert_eq!(antigravity_option_id(&outcome, &ask), None);
        outcome.answers.clear();
        assert_eq!(antigravity_option_id(&outcome, &ask), None);
    }

    #[test]
    fn antigravity_parser_preserves_ordinary_permissions_and_invalid_choices() {
        for (field, value) in [
            ("toolCallId", json!("tool-1")),
            ("toolCallId", json!("interaction_")),
            ("title", json!(" ")),
            ("kind", json!("execute")),
            ("status", json!("completed")),
            ("rawInput", json!({"command":"cargo build"})),
        ] {
            let mut call = antigravity_interaction();
            call[field] = value;
            assert!(
                parse_antigravity_ask(&call, &antigravity_choices()).is_none(),
                "{call}"
            );
        }
        for choices in [
            vec![],
            vec![("1".into(), "仅一项".into())],
            vec![("1".into(), "重复".into()), ("2".into(), "重复".into())],
            vec![("1".into(), "A".into()), ("1".into(), "B".into())],
            vec![("".into(), "A".into()), ("2".into(), "B".into())],
            vec![("1".into(), " ".into()), ("2".into(), "B".into())],
            (0..5)
                .map(|i| (i.to_string(), format!("选项{i}")))
                .collect(),
        ] {
            assert!(parse_antigravity_ask(&antigravity_interaction(), &choices).is_none());
        }
    }
}
