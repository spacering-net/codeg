use chrono::{DateTime, Utc};
use codeg_protocol::agent::AgentInstanceId;
use serde::{Deserialize, Serialize};

pub use crate::db::entities::work_task::WorkTaskStatus;

/// One folder-bound work task. Wire form mirrors `src/lib/types.ts`
/// (`WorkTask`).
#[derive(Debug, Clone, Serialize)]
pub struct WorkTaskInfo {
    pub id: i32,
    pub folder_id: i32,
    pub title: String,
    /// Opaque `WorkTaskConfig` snapshot (prompt blocks + per-task overrides);
    /// replayed at launch, never queried.
    pub config: serde_json::Value,
    pub status: WorkTaskStatus,
    pub failure_reason: Option<String>,
    pub last_error: Option<String>,
    pub run_seq: i32,
    pub sort_order: i32,
    pub worktree_folder_id: Option<i32>,
    /// A worktree is recorded but unusable: its folder row was removed, or its
    /// directory is gone from disk. Stamped by the list/get commands (the row
    /// itself cannot know) — the board reads it to stop offering a merge that
    /// can only fail.
    #[serde(default)]
    pub worktree_missing: bool,
    /// Wire name of the agent that runs — or ran — this task, resolved with
    /// the engine's own layering. Stamped by the list/get commands (the row
    /// stores only an optional override; the inherited value lives in the
    /// folder's settings), so the board and the list can draw its mark beside
    /// the title without a lookup per card. `None` = nothing configured
    /// anywhere, which is also the one case the engine refuses to launch.
    #[serde(default)]
    pub agent_type: Option<String>,
    /// The source of `agent_type` it is on, resolved with it, `agent_type`
    /// itself for the agent's own settings: what its conversation runs on,
    /// else the one fixed for it. `null` = by the rules when it starts (and
    /// with no agent, or one codeg does not know).
    #[serde(default)]
    pub agent_instance: Option<AgentInstanceId>,
    pub conversation_id: Option<i32>,
    /// Live ACP connection of the current generation — the transcript viewer
    /// attaches by it. Only meaningful while the task is running/awaiting;
    /// stale after a settle (gate on status client-side).
    pub connection_id: Option<String>,
    pub base_branch: Option<String>,
    pub base_sha: Option<String>,
    pub work_branch: Option<String>,
    pub cleanup_state: Option<String>,
    pub verdict: Option<String>,
    pub result_summary: Option<String>,
    pub files_changed: Option<i32>,
    pub additions: Option<i32>,
    pub deletions: Option<i32>,
    pub merge_commit: Option<String>,
    /// How a `done` task ended: 'merged' | 'delivered_pr' |
    /// 'accepted_without_merge'. `None` on live tasks and on rows that
    /// finished before the column existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_kind: Option<String>,
    /// `WorkTaskPreflight` snapshot (acceptance red/green light), if a
    /// preflight command ran for this review.
    pub preflight: Option<serde_json::Value>,
    /// The merge this reviewed task is waiting to run — the user clicked merge
    /// while another task of the same project was landing. `None` = not queued.
    /// Carries the options wholesale, not just the instant: the board ranks the
    /// queue by `queued_at`, and reopening the dialog on a queued task has to
    /// show the commit message and worktree choice already parked rather than
    /// silently replacing them with the defaults.
    pub merge_queued: Option<WorkTaskQueuedMerge>,
    pub archived_at: Option<DateTime<Utc>>,
    /// Planned start of a to-do task (`None` = no plan). Cleared the moment the
    /// task is claimed, by the scheduler or by hand.
    pub scheduled_at: Option<DateTime<Utc>>,
    /// The user put this settled (review / failed) task aside to handle later:
    /// the board files it under Done until they pick it back up. `None` = not
    /// put aside. Cleared by every transition out of review / failed.
    pub deferred_at: Option<DateTime<Utc>>,
    /// Forge provenance ('forge_issue' | 'forge_pr'); `None` = not forge-sourced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Canonical source key (`forge::source_key` output), for board deep-links.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_key: Option<String>,
    /// Source snapshot (URL, title, account id …), parsed from the row's JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_meta: Option<serde_json::Value>,
    /// Where a task WITHOUT forge provenance delivered its work, and the pull
    /// request it opened (`forge::WorkTaskDelivery`), parsed from the row's
    /// JSON. `None` until such a task is first delivered, and always on a
    /// forge-sourced task — that one's pull request is `source_meta.result_pr`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<serde_json::Value>,
    /// The personal-agent dispatch that created this task, when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal_agent_dispatch_id: Option<i32>,
    /// The reply drafted for each thread of a forge-sourced task, keyed by
    /// item number — what the write-back posts once the task is accepted.
    /// `None` = no draft (the comment is then the outcome line alone).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub writeback_drafts: Option<std::collections::BTreeMap<i64, String>>,
    /// The extension instance that created this task with `tasks/create`
    /// (`InstanceId`'s display form: `acme.board`, `dev:acme.board`). `None`
    /// = not an extension's task.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ext_instance: Option<String>,
    /// What the creating extension said the task is about (an issue key and
    /// its address), parsed from the row's JSON. Display only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ext_source: Option<WorkTaskExtSource>,
    /// Latest `agent_progress` milestone OF THIS GENERATION (filled by `list`
    /// for live tasks only — the card's realtime progress line). Scoped by
    /// `run_seq`: a retry, a follow-up and a merge each start a new one, and
    /// the previous round's last milestone is not this round's news.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_progress: Option<String>,
    /// This generation is parked on its pre-prompt context compaction — the
    /// agent is working, but on shrinking the session rather than on the task.
    /// Filled by `list` alongside `latest_progress`, and the only thing that
    /// explains a card sitting in `preparing`/`merging` for minutes.
    #[serde(default)]
    pub compacting: bool,
    /// This generation's turn has ended, but the agent still has background
    /// work going (a background shell, a monitor, the turn Claude Code starts
    /// on its own to read their results, a delegation), so the engine is
    /// holding the run open instead of settling it — settling would end the
    /// connection, and the work with it. Filled by `list` alongside
    /// `latest_progress`, from the generation's open `background_wait` event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_wait: Option<WorkTaskBackgroundWait>,
    /// The task waits for a connection to be usable again: its open turn, or a
    /// start that found every one used up (the task is a to-do again then).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_wait: Option<WorkTaskLimitWait>,
    /// The bound conversation's own model / options, as the next rerun will
    /// run them (codeg#1179) — stamped only on a single-task fetch
    /// (`work_task_get`), absent on lists and on a task with no conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_selection: Option<WorkTaskConversationSelection>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub settled_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// What a run held open past its turn's end is waiting for (see
/// [`WorkTaskInfo::background_wait`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkTaskBackgroundWait {
    /// When the turn ended and the wait began.
    pub since: DateTime<Utc>,
    /// The work still running at that moment, one short description each (a
    /// snapshot — the card names what the agent left running, not a live
    /// list).
    #[serde(default)]
    pub tasks: Vec<String>,
}

/// See [`WorkTaskInfo::limit_wait`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkTaskLimitWait {
    /// When it goes on; `None` when that isn't known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

/// One timeline entry of a task (append-only; see `work_task_event`).
#[derive(Debug, Clone, Serialize)]
pub struct WorkTaskEventInfo {
    pub id: i32,
    pub task_id: i32,
    pub kind: String,
    pub actor: String,
    pub payload: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
}

/// Create/update payload — the editor loads the whole task and saves it back
/// wholesale (title + captured composer config).
///
/// Deliberately has NO source field: forge provenance can only be minted by
/// the forge trigger command (which validates repo ownership and builds the
/// untrusted-data envelope server-side). A client-supplied draft must never be
/// able to forge it — the service takes provenance as a separate internal
/// parameter instead.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkTaskDraft {
    pub folder_id: i32,
    pub title: String,
    pub config: serde_json::Value,
}

/// Internal-only forge provenance handed to `work_task_service::create` by the
/// trigger command. Not a wire type: it never appears in any request DTO.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkTaskSource {
    /// 'forge_issue' | 'forge_pr'
    pub kind: String,
    /// Canonical key from `forge::source_key` — recomputed server-side. The
    /// task's lead item: its only one, unless `extra_keys` names more.
    pub key: String,
    /// The other items a task made from several related issues handles, in
    /// the task's own order after the lead. Empty for a task triggered from
    /// one item. Same derivation as `key`.
    #[serde(default)]
    pub extra_keys: Vec<String>,
    /// `ForgeSourceMeta` as JSON (URL, title, account id, PR head/base …).
    pub meta: serde_json::Value,
}

impl WorkTaskSource {
    /// Every item the task handles, lead first — what its
    /// `work_task_source_key` rows record.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.key).chain(self.extra_keys.iter())
    }
}

/// What an extension said a task it created is about: `WEB-142 · Jira`,
/// linking to the issue. Validated by the extension gateway before it is
/// stored (label up to 40 characters, key up to 80 printable ones, an
/// http(s) url up to 2 KB); shown on the card and the detail, and named in
/// one line of the pull request body. Mirrors `src/lib/types.ts`
/// (`WorkTaskExtSource`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkTaskExtSource {
    /// What the source is called (`Jira`).
    pub label: String,
    /// The item's key there (`WEB-142`).
    pub key: String,
    /// Where the item is (http or https).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Internal-only extension provenance handed to
/// `work_task_service::create_for_extension` by the extension gateway. Not a
/// wire type: no request DTO carries it, so neither the board nor an
/// extension can mint or omit it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkTaskExtOrigin {
    /// The calling extension instance (`InstanceId`'s display form).
    pub instance: String,
    /// What the extension said the task is about, validated.
    pub source: Option<WorkTaskExtSource>,
}

/// Wire DTO for a saved task template: a display name plus the title seed and
/// the same opaque `WorkTaskConfig` snapshot a task row stores.
#[derive(Debug, Clone, Serialize)]
pub struct WorkTaskTemplateInfo {
    pub id: i32,
    pub name: String,
    pub title: String,
    pub config: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Save payload for a template. Saving under an existing name updates that
/// template in place (upsert by exact name).
#[derive(Debug, Clone, Deserialize)]
pub struct WorkTaskTemplateDraft {
    pub name: String,
    pub title: String,
    pub config: serde_json::Value,
}

/// The structured shape stored inside `work_task.config`. Kept tolerant
/// (`#[serde(default)]`) so an older/newer snapshot still deserializes. Empty
/// optional fields inherit the folder's `WorkTaskFolderSettings` at launch —
/// the actually-effective values are recorded on a `config_effective` audit
/// event instead of being frozen here.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkTaskConfig {
    #[serde(default)]
    pub prompt_blocks: Vec<serde_json::Value>,
    #[serde(default)]
    pub display_text: String,
    /// Per-task agent override, as [`AgentPick`](crate::models::AgentPick)'s
    /// text form: the bare kind is by the rules (every task from before an
    /// agent had several sources), `kind@slug` one fixed source, `kind@own`
    /// the agent's own settings. `None` = inherit folder settings.
    #[serde(default)]
    pub agent_type: Option<String>,
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub config_values: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub label_snapshot: Option<serde_json::Value>,
    /// What the task's original work order produces. `Some("report")` marks a
    /// task whose first turn delivers findings in the reply rather than code
    /// changes (forge "plan first" / "review only" scenarios);
    /// the engine swaps the worktree guard's commit licence to match. `None`
    /// or an unrecognized value reads as a normal change-producing task — a
    /// config written by a newer build must still launch here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliverable: Option<String>,
    /// The branch this task is FOR: its worktree branches from that branch's
    /// tip, and the merge lands back onto it. `None` — every task created
    /// before this existed included — keeps the original behaviour: whatever
    /// the project folder is checked out on when the task is claimed. A
    /// pull-request task ignores it; its base comes from the pull request.
    ///
    /// Only the request lives here. The branch actually used is recorded on
    /// `work_task.base_branch` when the worktree is created, and everything
    /// downstream (merge, delivery, diff baseline) reads that column — so
    /// editing this afterwards cannot re-base a task that already ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The role assistant a personal-agent dispatch runs this task as — its
    /// name as it was at dispatch, for the card. Display only; the agent and
    /// options above are what runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_name: Option<String>,
    /// `true` = the selector tuple above (`agent_type` / `mode_id` /
    /// `config_values` / `label_snapshot`) is the task's own, fixed when it
    /// was created or explicitly edited, and is never re-resolved from the
    /// folder's task settings. `false` for every task from before this
    /// existed: it is resolved once at its next launch and stamped frozen.
    /// Server-owned — `work_task_service::update` derives it and never takes
    /// it from a client payload.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_config_frozen: bool,
    /// The start of the task's work branch an extension asked for
    /// (`tasks/create.branchHint`, validated there): the worktree branch is
    /// `{branch_hint}-{branch_suffix}` instead of `task/{id}`. `None` — every
    /// other task — keeps `task/{id}`. Like `deliverable`, no editor shows it
    /// and an edit that omits it keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_hint: Option<String>,
    /// Six random `[a-z0-9]` characters drawn once when a task with a
    /// `branch_hint` is created and fixed from then on (retries and edits
    /// keep it), so two installations handling the same issue never push the
    /// same branch. Not the task id: ids are per database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_suffix: Option<String>,
}

impl WorkTaskConfig {
    /// The work branch a task with this config asks for: `{hint}-{suffix}`
    /// when an extension gave a branch hint, else `task/{id}`.
    pub fn work_branch_name(&self, task_id: i32) -> String {
        let hint = self
            .branch_hint
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty());
        let suffix = self
            .branch_suffix
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (hint, suffix) {
            (Some(hint), Some(suffix)) => format!("{hint}-{suffix}"),
            _ => format!("task/{task_id}"),
        }
    }
}

/// What [`WorkTaskInfo::conversation_selection`] reports.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkTaskConversationSelection {
    pub conversation_id: i32,
    /// The conversation's folder (the task's worktree), for opening it.
    pub folder_id: i32,
    /// The conversation's agent (a task with a conversation keeps it).
    pub agent_type: String,
    /// The source it runs on, `agent_type` itself for the agent's own
    /// settings: the task's reruns stay on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<AgentInstanceId>,
    /// Config option values (model, effort, …) by option id.
    pub config_values: std::collections::BTreeMap<String, String>,
    /// The conversation predates stored selections: these are what its next
    /// connect would replay once and then keep.
    pub legacy: bool,
    /// A legacy task whose agent was changed while bound: its next run starts
    /// a new conversation with the task's own tuple instead.
    pub replaces_conversation: bool,
}

/// The one recognized [`WorkTaskConfig::deliverable`] value.
pub const DELIVERABLE_REPORT: &str = "report";

/// Per-folder defaults stored in `work_task_settings.config`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkTaskFolderSettings {
    /// The agent and maybe a source, as [`WorkTaskConfig::agent_type`] names
    /// them. `None` → fall back to the folder's default agent.
    #[serde(default)]
    pub default_agent_type: Option<String>,
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub config_values: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub label_snapshot: Option<serde_json::Value>,
    /// P1: the scheduler claims due todos automatically. Stored now, hidden in
    /// the P0 UI.
    #[serde(default)]
    pub auto_process: bool,
    /// Max concurrently active tasks per folder; 0 = unlimited.
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: i32,
    /// "squash" (default) | "merge"
    #[serde(default = "default_merge_strategy")]
    pub merge_strategy: String,
    /// Land reviewed tasks automatically: when a task settles into review and
    /// is actually mergeable (something to land, live worktree, preflight —
    /// when configured — green, no earlier merge failure on the row), the
    /// engine dispatches the same merge a click on the button would, with the
    /// agent writing the commit message and `delete_worktree_default` deciding
    /// the worktree.
    #[serde(default)]
    pub auto_merge: bool,
    /// Merge dialog's "delete worktree after merge" default.
    #[serde(default = "default_true")]
    pub delete_worktree_default: bool,
    /// Directory new task worktrees are created IN — each one still gets its
    /// own `<repo>-task-<id>` directory under it. `None`/blank keeps the
    /// historical layout: right next to the project folder. `~` expands to the
    /// home directory and a relative path resolves against the project folder,
    /// so a typed value behaves like it reads.
    #[serde(default)]
    pub worktree_root: Option<String>,
    /// P2: `folder_command` id run in the worktree when a task settles into
    /// review — the acceptance red/green light. `None` = no preflight.
    #[serde(default)]
    pub preflight_command_id: Option<i32>,
    /// Free-form preflight shell line; takes precedence over
    /// `preflight_command_id` when non-empty.
    #[serde(default)]
    pub preflight_command: Option<String>,
    /// Shell line run inside a freshly created worktree before the agent
    /// starts (deps install, env seeding). Not re-run on reused worktrees.
    #[serde(default)]
    pub init_command: Option<String>,
    /// Context-window occupancy (percent, 0–100) at or above which a launch
    /// that RESUMES the task's session compacts before it prompts: the engine
    /// sends [`Self::compact_command`], waits for that turn to finish, and only
    /// then sends the round's own message. `0` (the default) disables the whole
    /// check — nothing is measured and no extra turn is ever sent.
    ///
    /// Only resumed launches (retry / follow-up / merge) are eligible: a fresh
    /// session starts empty, so there is nothing to compact.
    #[serde(default)]
    pub auto_compact_percent: i32,
    /// The command sent to compact, verbatim (e.g. `/compact`). Blank/`None`
    /// resolves per agent — see `work_task::compact::resolve_compact_command`
    /// — which is why this is an override rather than a required setting.
    #[serde(default)]
    pub compact_command: Option<String>,
    /// User-authored instructions appended *after* the built-in prompt of a
    /// launch stage — project conventions or personal preferences the standard
    /// wording can't cover. Keys are the stage identifiers the engine already
    /// stamps on its `round` events (`work` / `retry` / `return` / `merge`),
    /// plus the reserved key `all`, which is appended to every stage. Unknown
    /// keys are ignored, so a future stage needs no schema change.
    #[serde(default)]
    pub stage_prompts: std::collections::BTreeMap<String, String>,
}

impl Default for WorkTaskFolderSettings {
    fn default() -> Self {
        Self {
            default_agent_type: None,
            mode_id: None,
            config_values: Default::default(),
            label_snapshot: None,
            auto_process: false,
            max_concurrent: default_max_concurrent(),
            merge_strategy: default_merge_strategy(),
            auto_merge: false,
            delete_worktree_default: true,
            worktree_root: None,
            preflight_command_id: None,
            preflight_command: None,
            init_command: None,
            auto_compact_percent: 0,
            compact_command: None,
            stage_prompts: Default::default(),
        }
    }
}

/// Reserved `stage_prompts` key whose text is appended to every launch stage.
pub const STAGE_PROMPT_ALL: &str = "all";

/// What the user means by a follow-up on a reviewed task. The board offers one
/// neutral "follow up" action; the intent picks the wording the agent actually
/// receives, because "have another look at this" and "why did you do it that
/// way?" call for opposite behaviour from the same text box.
///
/// Deliberately NOT a stored column: an intent only ever shapes one prompt, so
/// it lives in the launch mode and on the `user_action` / `round` timeline
/// events. `round_kind()` stays `"return"` for every intent, so the folder's
/// per-stage prompt settings keep their four stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpIntent {
    /// Review feedback to act on — the historical "return" behaviour, and the
    /// default so an unlabelled follow-up keeps composing exactly as before.
    #[default]
    Revise,
    /// The work so far stands; extend it.
    Continue,
    /// A question about the work. Answering must not touch the worktree.
    Question,
    /// Re-check the work before acceptance. Complete on its own, so it is the
    /// one intent that may be sent without any text.
    Verify,
}

impl FollowUpIntent {
    pub fn as_str(self) -> &'static str {
        match self {
            FollowUpIntent::Revise => "revise",
            FollowUpIntent::Continue => "continue",
            FollowUpIntent::Question => "question",
            FollowUpIntent::Verify => "verify",
        }
    }

    /// Whether this intent is a complete instruction without user text.
    pub fn allows_empty(self) -> bool {
        matches!(self, FollowUpIntent::Verify)
    }

    /// Decode a wire value. Absent → `Revise` (older clients, and the value the
    /// historical behaviour corresponds to); an unrecognized string is an error
    /// rather than a silent fallback, so a typo surfaces instead of quietly
    /// composing the wrong prompt.
    pub fn from_wire(value: Option<&str>) -> Result<Self, String> {
        match value {
            None => Ok(FollowUpIntent::Revise),
            Some("revise") => Ok(FollowUpIntent::Revise),
            Some("continue") => Ok(FollowUpIntent::Continue),
            Some("question") => Ok(FollowUpIntent::Question),
            Some("verify") => Ok(FollowUpIntent::Verify),
            Some(other) => Err(format!("unknown follow-up intent: {other}")),
        }
    }
}

fn default_max_concurrent() -> i32 {
    2
}

fn default_merge_strategy() -> String {
    "squash".to_string()
}

fn default_true() -> bool {
    true
}

/// What a `merging` row is actually doing. The status is shared because both
/// operations are "in flight, not cancelable, settles by itself"; everything
/// past that differs, so recovery must read this before it touches any
/// operation-specific field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkTaskMergeOp {
    /// Land on the base branch, driven by the agent in its session. The
    /// historical (and still default) meaning of `merging`, which is why
    /// `#[default]` sits here: every merge state written before this field
    /// existed is a land.
    #[default]
    Land,
    /// Push the work branch to the source forge and open/adopt a pull request.
    /// Executed deterministically by the engine — no agent, no session.
    DeliverPr,
}

/// The in-flight intent persisted (as JSON in `work_task.merge_state`) in the
/// same transaction as the review→merging CAS.
///
/// For `op = Land` the merge is performed by the agent in its session and the
/// engine settles from git truth against `pre_merge_head` (base advanced + work
/// content contained), never from the agent's word.
///
/// For `op = DeliverPr` the engine does the work itself and settles from the
/// forge's answer, anchored on `expected_head`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkTaskMergeState {
    /// Which operation is in flight. Absent in every row written before
    /// delivery existed — those are all lands, which is what the default says.
    #[serde(default)]
    pub op: WorkTaskMergeOp,
    /// Land only: project-folder HEAD right before the merge generation was
    /// dispatched. Empty on a delivery, which never touches the base branch —
    /// and an empty value can never be mistaken for a real HEAD, so a
    /// misrouted delivery reads as "did not land" and bounces to review.
    #[serde(default)]
    pub pre_merge_head: String,
    /// Land only: the commit message the agent is told to use ("" when
    /// auto-generated).
    #[serde(default)]
    pub message: String,
    /// Land only: "squash" | "merge"
    #[serde(default)]
    pub strategy: String,
    /// Whether the user asked to delete the worktree after landing — or, on a
    /// delivery, after it settles `done` — persisted so crash recovery can
    /// honor the choice when it back-fills `done`. Never set together with
    /// `keep_in_review`: a task that stays in review keeps its checkout.
    #[serde(default)]
    pub delete_worktree: bool,
    /// The agent writes the commit message itself (`message` is empty then).
    #[serde(default)]
    pub auto_message: bool,
    /// Land only: free-form instructions the user typed for THIS landing (how
    /// to resolve conflicts, what else to touch on the way). Persisted with the
    /// rest of the dispatch so a merge generation relaunched from this row is
    /// told the same thing the first one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Delivery only: the branch name pushed to the source repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_branch: Option<String>,
    /// Delivery only: the work-branch commit OID recorded BEFORE the push —
    /// the anchor crash recovery matches a pull request against. Without it,
    /// recovery could adopt a same-named branch's unrelated PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<String>,
    /// Delivery only: the title the user gave the pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_title: Option<String>,
    /// Delivery only: the description the user approved for the pull request
    /// it opens, already normalized. Persisted with the title so a pull
    /// request this delivery opens on a later step (or a retry) carries the
    /// same words. Absent = the fixed body (every row written before it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_body: Option<String>,
    /// Delivery only: open the pull request as a draft.
    #[serde(default)]
    pub draft: bool,
    /// Delivery only: the user chose NOT to finish the task with this
    /// delivery, so it settles back to review — the pull request recorded on
    /// the row, the worktree kept — instead of to `done`, and its next
    /// delivery pushes into that same pull request. `false` on every row
    /// written before the choice existed, which is what they all did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_in_review: bool,
    /// Delivery only, and only for a task without forge provenance: the
    /// repository and account this delivery pushes with. Persisted because
    /// such a task has nothing else naming them until its first delivery
    /// settles — crash recovery must ask the same forge, as the same account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::forge::target::DeliveryTarget>,
    /// Delivery only: the pull request this delivery pushes INTO — the one an
    /// earlier delivery opened and the task stayed in review after. Absent
    /// when it opens (or adopts by branch) a pull request instead, and on a
    /// pull-request task, whose number is part of its own identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_number: Option<i64>,
}

/// A merge the user asked for while the folder's one merge slot was busy,
/// parked as JSON in `work_task.pending_merge` and dispatched by the folder's
/// merge pump when the slot frees. Merges into one base branch can only run one
/// at a time, so the queue is what lets a user accept a whole review column in
/// one pass instead of babysitting each landing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkTaskQueuedMerge {
    /// The commit message the user typed; `None` = the agent writes it.
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub delete_worktree: bool,
    /// Extra instructions for the merge agent, kept with the parked intent so a
    /// merge that waited its turn lands under the same directions the user gave
    /// when they queued it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// When the task took its place in line — the pump's ordering key, kept
    /// across a re-queue so changing the options doesn't jump the line.
    pub queued_at: DateTime<Utc>,
}

/// Outcome of the folder's preflight command for one review generation,
/// serialized into `work_task.preflight` (and mirrored on the wire verbatim).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkTaskPreflight {
    /// "running" | "passed" | "failed"
    pub status: String,
    /// Display name of the folder command that ran.
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Trailing combined output (capped) — shown when the light is red.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
    /// Which run of the command this light belongs to — minted when the run
    /// writes its `running` light. The run's verdict is only written while the
    /// row still holds that exact light, so a run whose light was cleared
    /// (the task's content changed under it) or replaced by a newer run cannot
    /// put a stale verdict back. `None` on lights written before this existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// Changed file of a task worktree vs. its recorded base (`git diff --numstat`).
#[derive(Debug, Clone, Serialize)]
pub struct WorkTaskChangedFile {
    pub file: String,
    pub additions: i32,
    pub deletions: i32,
}

/// A file a task worktree holds uncommitted (`git status`): what committing
/// the leftovers before a delivery would add. `status` is one letter — `A`
/// added or untracked, `M` modified, `D` deleted, `R` renamed or copied.
#[derive(Debug, Clone, Serialize)]
pub struct WorkTaskUncommittedFile {
    pub file: String,
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings rows written before stage prompts existed must keep decoding —
    /// the column is one JSON blob, so a missing key is the migration.
    #[test]
    fn legacy_settings_json_decodes_without_stage_prompts() {
        let legacy = r#"{
            "default_agent_type": "claude_code",
            "mode_id": null,
            "config_values": {},
            "auto_process": true,
            "max_concurrent": 3,
            "merge_strategy": "merge",
            "delete_worktree_default": false,
            "init_command": "pnpm install",
            "forge_writeback": true
        }"#;
        // `forge_writeback` above is a RETIRED key: the write-back choice moved
        // onto each task's own source metadata (the trigger dialog asks per work
        // item). A folder configured while it existed must still decode, and the
        // stale value must not resurrect itself anywhere.
        let settings: WorkTaskFolderSettings =
            serde_json::from_str(legacy).expect("legacy settings decode");
        assert!(settings.stage_prompts.is_empty());
        assert!(!settings.auto_merge);
        assert_eq!(settings.max_concurrent, 3);
        assert_eq!(settings.merge_strategy, "merge");
        assert!(settings.auto_process);
        assert!(!settings.delete_worktree_default);
        assert_eq!(settings.init_command.as_deref(), Some("pnpm install"));
    }
}
