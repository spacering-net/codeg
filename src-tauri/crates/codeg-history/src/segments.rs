//! Conversation segments (task A24; DESIGN §5B "Segments", §2.3, §16.8): the
//! pieces a conversation that moved between instances is read as.
//!
//! A conversation starts on its original instance and session. Its committed
//! moves (`conversation_instance_move`, folded by `seq`) change that:
//!
//! - `ResumeInGroup` and `Transplant` continue the same native session under
//!   another instance (a Transplant copies the files first). The segment goes
//!   on: its instance, external id and store become the move's `to_*`, and a
//!   `segment_boundary` marks the change inside it (an *inner* boundary).
//! - `FreshWithHistory` and `FreshWithHandoff` start a new native session. The
//!   segment they leave ends at its final store; a new one opens, labelled
//!   `s<seq>`, its first item that move's `segment_boundary`. What the session
//!   was given of the earlier ones is theirs to show
//!   (`AgentParser::get_segment`).
//!
//! Every segment, the original included, is read exactly once, from its final
//! store: `A:x → Fresh B:y → Transplant C:y → Fresh D:z` reads A:x, C:y and
//! D:z. Pending and rolled-back moves never happened as far as history goes.
//!
//! # Labels
//!
//! [`segment_label`] is the `segment` string the history parsers
//! (`AgentParser::read_events`) and the live drivers put in item ids: `s0` for
//! the original segment, `s<seq>` for one the committed move with that `seq`
//! opened. A `segment_boundary` item is
//! `<label>:move:<seq>` ([`Boundary::item_id`]), `<label>` being the segment it
//! stands in.
//!
//! # Stores
//!
//! A segment's store is where its session's native files are, recorded on
//! the move rows ([`SegmentStore`]) so reading a segment never depends on its
//! instance still existing (a deleted account keeps its home as a tombstone).
//! The original segment's store is the first move's `from_store`; every later
//! one is the `to_store` of the move that last changed it. When no move names
//! the store of the last segment (a conversation that never moved, a row from
//! before stores were recorded), [`Segment::store`] is `None` and the caller
//! resolves the conversation's current instance.
//!
//! No database or file access; building a launch's store reads Codeg's own
//! environment, which the launched agent inherits.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_db_schema::db::entities::conversation_instance_move::{self, MoveStatus};
use codeg_protocol::agent::{
    AgentInstanceId, Item, ItemBody, ItemId, ItemStatus, MoveMethod, MoveReason, OutReason,
};
use serde::{Deserialize, Serialize};

use crate::models::AgentType;
use crate::parsers::AgentEnv;

/// The segment label of the conversation's original segment (`None`) or of
/// the one the committed move `seq` opened.
pub fn segment_label(opened_by_move: Option<i32>) -> String {
    match opened_by_move {
        None => "s0".to_owned(),
        Some(seq) => format!("s{seq}"),
    }
}

/// Where a segment's native session store is: the variables its kind's history
/// parser finds the store through, each holding the location the launch
/// effectively used, and nothing else (never a credential).
///
/// # Format
///
/// The JSON the move engine writes into `conversation_instance_move.from_store`
/// / `to_store`: `{"env": {"<VAR>": "<value>", …}}`, `env` left out when empty.
/// The variables are the ones [`SegmentStore::vars`] lists for the kind, and
/// every one of them is there: an absolute path, or `""`, which the parser
/// reads as unset (it never falls through to Codeg's own environment). Build
/// it with [`SegmentStore::from_home`] from the instance's `ResolvedLaunch`,
/// so what a move writes is exactly what history reads; read it back with
/// [`SegmentStore::from_json`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentStore {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
}

/// OpenCode's database variable: a store variable, not a root.
const OPENCODE_DB: &str = "OPENCODE_DB";

/// One directory root of a kind, as its history parser is pointed at it.
#[derive(Debug, Clone, Copy)]
struct Root {
    /// The root's key in `ResolvedLaunch.home`: the first of the catalog's
    /// `home_vars` for it.
    key: &'static str,
    /// The variable the parser reads the root from.
    var: &'static str,
    /// The directory name the parser joins onto `var`'s value
    /// (`GEMINI_CLI_HOME` → `<value>/.gemini`, `XDG_DATA_HOME` →
    /// `<value>/opencode`); `None` when `var` names the directory itself.
    joined: Option<&'static str>,
    /// The parser can't find the kind's history without it. A root that
    /// isn't is set to `""` when the launch can't locate it, so the parser
    /// takes it from the one that is (Pi's and DeepSeek's `sessions`).
    required: bool,
}

impl Root {
    /// `var` names the root itself.
    const fn dir(var: &'static str) -> Self {
        Self {
            key: var,
            var,
            joined: None,
            required: true,
        }
    }

    /// `var` names the directory the parser joins `joined` onto.
    const fn parent(var: &'static str, joined: &'static str) -> Self {
        Self {
            key: var,
            var,
            joined: Some(joined),
            required: true,
        }
    }

    /// `var` names the root itself, and the parser has a fallback for it.
    const fn optional(var: &'static str) -> Self {
        Self {
            key: var,
            var,
            joined: None,
            required: false,
        }
    }

    /// What `var` is set to for the root at `dir`; `None` when the parser's
    /// rule can't name `dir` (its name isn't `joined`, it has no parent).
    /// Paths that aren't UTF-8 are kept lossily.
    fn value(&self, dir: &Path) -> Option<String> {
        let named = match self.joined {
            None => dir,
            Some(name) if dir.file_name() == Some(OsStr::new(name)) => dir.parent()?,
            Some(_) => return None,
        };
        Some(named.to_string_lossy().into_owned()).filter(|value| !value.is_empty())
    }
}

/// The roots `kind`'s history parser locates its store from (`parsers::*`'s
/// `*_for_env` resolvers), keyed the way `ResolvedLaunch.home` keys them (the
/// first of each root's catalog `home_vars`). A kind whose parser reads no
/// such variable has none.
fn roots(kind: AgentType) -> Vec<Root> {
    match kind {
        AgentType::ClaudeCode => vec![Root::dir("CLAUDE_CONFIG_DIR")],
        AgentType::Codex => vec![Root::dir("CODEX_HOME")],
        // `resolve_gemini_base_dir_from`: `<GEMINI_CLI_HOME>/.gemini`.
        AgentType::Gemini => vec![Root::parent("GEMINI_CLI_HOME", ".gemini")],
        // `resolve_opencode_base_dir_for_env`: `<XDG_DATA_HOME>/opencode`.
        AgentType::OpenCode => vec![Root::parent("XDG_DATA_HOME", "opencode")],
        // `CLINE_DATA_DIR` wins over `CLINE_DIR`.
        AgentType::Cline => vec![Root::dir("CLINE_DATA_DIR")],
        AgentType::Hermes => vec![Root::dir("HERMES_HOME")],
        AgentType::CodeBuddy => vec![Root::dir("CODEBUDDY_CONFIG_DIR")],
        AgentType::KimiCode => vec![Root::dir("KIMI_CODE_HOME")],
        AgentType::Pi => vec![
            Root::dir("PI_CODING_AGENT_DIR"),
            Root::optional("PI_CODING_AGENT_SESSION_DIR"),
        ],
        AgentType::Grok => vec![Root::dir("GROK_HOME")],
        // `CURSOR_CONFIG_DIR` wins over `XDG_CONFIG_HOME`.
        AgentType::Cursor => vec![Root::dir("CURSOR_CONFIG_DIR")],
        AgentType::DeepSeek => vec![
            Root::dir("DSH_HOME"),
            Root::optional("DEEPSEEK_ACP_SESSIONS_ROOT"),
        ],
        // `QODER_CONFIG_DIR` (the directory, its name applied) wins over
        // `QODER_CLI_HOME` / `QODER_CONFIG_DIR_NAME`.
        AgentType::Qoder => vec![Root::dir("QODER_CONFIG_DIR")],
        AgentType::Antigravity => vec![Root::dir("GEMINI_HOME")],
        AgentType::Kiro => vec![Root::dir("KIRO_HOME")],
        _ => Vec::new(),
    }
}

/// The database the OpenCode launched with `env_set` / `env_remove` over
/// Codeg's environment opens, by its own rule (`path.resolve(data,
/// $OPENCODE_DB)`, `parsers::opencode::resolve_opencode_db_path_for_env`)
/// under the resolved `data_dir`: an absolute path, `:memory:` (no history
/// on disk), or `""` for the default `opencode.db` there.
fn opencode_db(
    data_dir: &Path,
    env_set: &BTreeMap<String, String>,
    env_remove: &[String],
) -> String {
    let mut overlay: BTreeMap<String, String> = env_remove
        .iter()
        .map(|name| (name.clone(), String::new()))
        .collect();
    overlay.extend(
        env_set
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    let launch = AgentEnv::from_overrides(overlay);
    match launch.var_os(OPENCODE_DB).filter(|name| !name.is_empty()) {
        None => String::new(),
        Some(name) if name == ":memory:" => ":memory:".to_owned(),
        Some(name) => data_dir.join(name).to_string_lossy().into_owned(),
    }
}

impl SegmentStore {
    /// The store of a launch: `home` is `ResolvedLaunch.home` (each root,
    /// keyed by its first home variable, and the directory it effectively
    /// names), `env_set` / `env_remove` its env, read only for a store
    /// variable (OpenCode's `OPENCODE_DB`, resolved against the resolved data
    /// dir). Each root becomes the variable its parser reads, in the form the
    /// parser reads it (`GEMINI_CLI_HOME` is the parent of the `.gemini`
    /// home). `None` when `home` lacks a root the parser can't do without.
    pub fn from_home(
        kind: AgentType,
        home: &BTreeMap<String, PathBuf>,
        env_set: &BTreeMap<String, String>,
        env_remove: &[String],
    ) -> Option<Self> {
        let mut env = BTreeMap::new();
        for root in roots(kind) {
            match home.get(root.key).and_then(|dir| root.value(dir)) {
                Some(value) => {
                    env.insert(root.var.to_owned(), value);
                }
                None if root.required => return None,
                None => {
                    env.insert(root.var.to_owned(), String::new());
                }
            }
        }
        if kind == AgentType::OpenCode {
            let data_dir = home.get("XDG_DATA_HOME")?;
            env.insert(
                OPENCODE_DB.to_owned(),
                opencode_db(data_dir, env_set, env_remove),
            );
        }
        Some(Self { env })
    }

    /// The `ResolvedLaunch.home` keys [`from_home`](Self::from_home) reads for
    /// `kind`.
    pub fn home_keys(kind: AgentType) -> Vec<&'static str> {
        roots(kind).iter().map(|root| root.key).collect()
    }

    /// Every variable a store of `kind` holds.
    pub fn vars(kind: AgentType) -> Vec<&'static str> {
        let mut vars: Vec<&'static str> = roots(kind).iter().map(|root| root.var).collect();
        if kind == AgentType::OpenCode {
            vars.push(OPENCODE_DB);
        }
        vars
    }

    /// The variables, by name: only [`vars`](Self::vars) of its kind.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// The environment a history parser reads this store with
    /// (`parsers::build_agent_parser`).
    pub fn to_agent_env(&self) -> AgentEnv {
        AgentEnv::from_overrides(self.env.clone())
    }

    /// The column value (see the type docs).
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }

    /// A column value of a `kind` store read back, holding only `kind`'s
    /// [`vars`](Self::vars) (anything else is dropped); `None` when absent,
    /// not this shape, or missing one of those variables (the parser would
    /// take it from Codeg's own environment) or a root it can't do without.
    pub fn from_json(kind: AgentType, raw: Option<&str>) -> Option<Self> {
        let mut store: Self = serde_json::from_str(raw?).ok()?;
        let vars = Self::vars(kind);
        store
            .env
            .retain(|name, _| vars.contains(&name.as_str()));
        if vars.iter().any(|var| !store.env.contains_key(*var)) {
            return None;
        }
        let located = roots(kind)
            .iter()
            .filter(|root| root.required)
            .all(|root| store.env.get(root.var).is_some_and(|value| !value.is_empty()));
        located.then_some(store)
    }
}

/// One change of the instance or the session: a committed move row.
#[derive(Debug, Clone, PartialEq)]
pub struct Boundary {
    pub seq: i32,
    pub from_instance: AgentInstanceId,
    pub to_instance: AgentInstanceId,
    pub method: MoveMethod,
    pub reason: MoveReason,
    /// What was the matter with `from_instance`, and the usage window it was.
    pub because: Option<OutReason>,
    pub window: Option<String>,
    /// The model it goes on with, when that is another one.
    pub model: Option<String>,
    /// The item the move happened after, as the move engine recorded it.
    pub anchor_item: Option<String>,
    /// When it committed (when it was written, for a row with no commit time).
    pub at: DateTime<Utc>,
}

impl Boundary {
    /// Its `segment_boundary` item's id inside the segment labelled `label`.
    pub fn item_id(&self, label: &str) -> ItemId {
        ItemId::new(format!("{label}:move:{}", self.seq))
    }

    /// Its `segment_boundary` item inside the segment labelled `label`: no
    /// turn (it counts with the turn before it), already completed.
    pub fn item(&self, label: &str) -> Item {
        Item {
            id: self.item_id(label),
            turn_id: None,
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(self.at),
            body: ItemBody::SegmentBoundary {
                from_instance: self.from_instance.clone(),
                to_instance: self.to_instance.clone(),
                method: self.method,
                reason: self.reason,
                because: self.because,
                window: self.window.clone(),
                model: self.model.clone(),
            },
        }
    }

    /// The same session on the same instance: nothing to show.
    fn is_reopening(&self) -> bool {
        self.reason == MoveReason::Reopened && !self.method.opens_segment()
    }
}

/// One stretch of a conversation read from one native session.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    /// [`segment_label`].
    pub label: String,
    /// The instance it ended on.
    pub instance: AgentInstanceId,
    pub kind: AgentType,
    /// Its native session; `None` when no row named one.
    pub external_id: Option<String>,
    /// Its final store; `None` when no move names it (see the module docs).
    pub store: Option<SegmentStore>,
    /// The move into a new session that opened it; `None` for the original.
    pub boundary_before: Option<Boundary>,
    /// The `ResumeInGroup` / `Transplant` moves inside it, by `seq`; not the
    /// ones that only opened its session again.
    pub inner_boundaries: Vec<Boundary>,
}

impl Segment {
    fn original(instance: AgentInstanceId, external_id: Option<String>) -> Self {
        Self {
            label: segment_label(None),
            kind: instance.kind(),
            instance,
            external_id,
            store: None,
            boundary_before: None,
            inner_boundaries: Vec::new(),
        }
    }
}

/// The segments of a conversation that started on `original_instance` with
/// `original_external_id`, from its move rows (in any order, any status):
/// the committed ones folded by `seq` (module docs). Never empty. A row whose
/// instance doesn't parse is skipped; an unknown `method` counts as
/// `ResumeInGroup` and an unknown `reason` as `Manual` (logged once per call).
pub fn fold_segments(
    original_instance: AgentInstanceId,
    original_external_id: Option<String>,
    moves: &[conversation_instance_move::Model],
) -> Vec<Segment> {
    let mut committed: Vec<&conversation_instance_move::Model> = moves
        .iter()
        .filter(|row| row.status == MoveStatus::Committed)
        .collect();
    committed.sort_by_key(|row| row.seq);

    let mut warned = false;
    let mut segments = Vec::new();
    let mut current = Segment::original(original_instance, original_external_id);
    for row in committed {
        let Some(boundary) = boundary_of(row, &mut warned) else {
            continue;
        };
        // The store the segment was on when it moved: the original
        // segment's (its tombstone keeps it), or one an earlier move left
        // unnamed.
        if current.store.is_none() {
            current.store =
                SegmentStore::from_json(boundary.from_instance.kind(), row.from_store.as_deref());
        }
        let to_store =
            SegmentStore::from_json(boundary.to_instance.kind(), row.to_store.as_deref());
        if boundary.method.opens_segment() {
            let next = Segment {
                label: segment_label(Some(row.seq)),
                kind: boundary.to_instance.kind(),
                instance: boundary.to_instance.clone(),
                external_id: row.to_external_id.clone(),
                store: to_store,
                boundary_before: Some(boundary),
                inner_boundaries: Vec::new(),
            };
            segments.push(std::mem::replace(&mut current, next));
        } else {
            current.kind = boundary.to_instance.kind();
            current.instance = boundary.to_instance.clone();
            if let Some(external_id) = &row.to_external_id {
                current.external_id = Some(external_id.clone());
            }
            current.store = to_store;
            if !boundary.is_reopening() {
                current.inner_boundaries.push(boundary);
            }
        }
    }
    segments.push(current);
    segments
}

/// [`fold_segments`] for a conversation as its row stands now: it started on
/// the first committed move's `from_instance` / `from_external_id` (on
/// `current_instance` / `current_external_id` when it never moved), and its
/// last segment is the row's current instance and session. The row is what a
/// commit writes, so it wins over the fold for the last segment: a later id
/// change (a Claude `/clear` rollover) is the row's, and a last segment whose
/// instance isn't the row's loses its store, so the caller resolves the
/// row's instance.
pub fn segments_of(
    current_instance: AgentInstanceId,
    current_external_id: Option<String>,
    moves: &[conversation_instance_move::Model],
) -> Vec<Segment> {
    let first = moves
        .iter()
        .filter(|row| row.status == MoveStatus::Committed)
        .filter_map(|row| Some((row.seq, row.from_instance.parse::<AgentInstanceId>().ok()?, row)))
        .min_by_key(|(seq, ..)| *seq);
    let (original_instance, original_external_id) = match first {
        Some((_, instance, row)) => (instance, row.from_external_id.clone()),
        None => (current_instance.clone(), current_external_id.clone()),
    };
    let mut segments = fold_segments(original_instance, original_external_id, moves);
    if let Some(last) = segments.last_mut() {
        if last.instance != current_instance {
            last.kind = current_instance.kind();
            last.instance = current_instance;
            last.store = None;
        }
        if current_external_id.is_some() {
            last.external_id = current_external_id;
        }
    }
    segments
}

/// `row` as a boundary, committed or about to be; `None` when an instance
/// doesn't parse.
pub fn boundary_of(
    row: &conversation_instance_move::Model,
    warned: &mut bool,
) -> Option<Boundary> {
    let from_instance = row.from_instance.parse::<AgentInstanceId>();
    let to_instance = row.to_instance.parse::<AgentInstanceId>();
    let (Ok(from_instance), Ok(to_instance)) = (from_instance, to_instance) else {
        tracing::warn!(
            target: "codeg_lib::segments",
            conversation_id = row.conversation_id,
            seq = row.seq,
            from_instance = %row.from_instance,
            to_instance = %row.to_instance,
            "a move names an instance that doesn't parse; skipped"
        );
        return None;
    };
    let method = wire::<MoveMethod>(&row.method);
    let reason = wire::<MoveReason>(&row.reason);
    if (method.is_none() || reason.is_none()) && !*warned {
        *warned = true;
        tracing::warn!(
            target: "codeg_lib::segments",
            conversation_id = row.conversation_id,
            seq = row.seq,
            method = %row.method,
            reason = %row.reason,
            "a move has a method or reason this build doesn't know; \
             read as resume_in_group / manual"
        );
    }
    Some(Boundary {
        seq: row.seq,
        from_instance,
        to_instance,
        method: method.unwrap_or(MoveMethod::ResumeInGroup),
        reason: reason.unwrap_or(MoveReason::Manual),
        because: row.failure_code.as_deref().and_then(wire),
        window: row.window_id.clone(),
        model: row.to_model.clone(),
        anchor_item: row.anchor_item.clone(),
        at: row.committed_at.unwrap_or(row.created_at),
    })
}

/// A snake_case wire value read as its contract enum.
fn wire<T: serde::de::DeserializeOwned>(raw: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid instance id")
    }

    /// The store of `instance`'s kind whose (first) root is `dir`.
    fn store(instance: &str, dir: &str) -> SegmentStore {
        let kind = id(instance).kind();
        let key = SegmentStore::home_keys(kind)[0];
        SegmentStore::from_home(
            kind,
            &BTreeMap::from([(key.to_owned(), PathBuf::from(dir))]),
            &BTreeMap::new(),
            &[],
        )
        .expect("a store")
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("a valid time")
    }

    /// A move row; `stores` = (from, to) home directories.
    fn row(
        seq: i32,
        method: &str,
        from: &str,
        to: &str,
        external_ids: (&str, &str),
        stores: (&str, &str),
        status: MoveStatus,
    ) -> conversation_instance_move::Model {
        conversation_instance_move::Model {
            id: seq,
            conversation_id: 7,
            seq,
            from_instance: from.to_owned(),
            to_instance: to.to_owned(),
            from_external_id: Some(external_ids.0.to_owned()),
            to_external_id: Some(external_ids.1.to_owned()),
            from_store: Some(store(from, stores.0).to_json()),
            to_store: Some(store(to, stores.1).to_json()),
            method: method.to_owned(),
            reason: "manual".to_owned(),
            actor: "interactive".to_owned(),
            status,
            planned_files: "[]".to_owned(),
            anchor_item: Some(format!("anchor-{seq}")),
            failure_code: None,
            window_id: None,
            resets_at: None,
            carried: None,
            from_model: None,
            to_model: None,
            from_selection: None,
            from_end: None,
            to_start: None,
            first_message: None,
            first_message_id: None,
            created_at: at(i64::from(seq)),
            committed_at: (status == MoveStatus::Committed).then(|| at(i64::from(seq) + 100)),
            rolled_back_at: None,
        }
    }

    /// `A:x → Fresh B:y → Transplant C:y → Fresh D:z`.
    fn example() -> Vec<conversation_instance_move::Model> {
        vec![
            row(
                1,
                "fresh_with_handoff",
                "claude_code",
                "claude_code@b",
                ("x", "y"),
                ("/homes/a", "/homes/b"),
                MoveStatus::Committed,
            ),
            row(
                2,
                "transplant",
                "claude_code@b",
                "claude_code@c",
                ("y", "y"),
                ("/homes/b", "/homes/c"),
                MoveStatus::Committed,
            ),
            row(
                3,
                "fresh_with_history",
                "claude_code@c",
                "claude_code@d",
                ("y", "z"),
                ("/homes/c", "/homes/d"),
                MoveStatus::Committed,
            ),
        ]
    }

    /// Each segment as `<label> <instance> <session> <store dir>` (`-` for
    /// none).
    fn reads(segments: &[Segment]) -> Vec<String> {
        segments
            .iter()
            .map(|segment| {
                let dir = segment
                    .store
                    .as_ref()
                    .and_then(|store| store.env().values().next())
                    .map_or("-", String::as_str);
                format!(
                    "{} {} {} {dir}",
                    segment.label,
                    segment.instance,
                    segment.external_id.as_deref().unwrap_or("-"),
                )
            })
            .collect()
    }

    #[test]
    fn labels_are_s0_and_the_opening_moves_seq() {
        assert_eq!(segment_label(None), "s0");
        assert_eq!(segment_label(Some(3)), "s3");
    }

    #[test]
    fn the_design_example_reads_each_segment_once_from_its_final_store() {
        let segments = fold_segments(id("claude_code"), Some("x".into()), &example());
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@c y /homes/c",
                "s3 claude_code@d z /homes/d",
            ]
        );
        assert_eq!(segments[0].boundary_before, None);
        assert!(segments[0].inner_boundaries.is_empty());

        let opened = segments[1].boundary_before.as_ref().expect("s1 opened by a move");
        assert_eq!(opened.seq, 1);
        assert_eq!(opened.method, MoveMethod::FreshWithHandoff);
        assert_eq!(opened.from_instance, id("claude_code"));
        assert_eq!(opened.to_instance, id("claude_code@b"));
        assert_eq!(opened.at, at(101));
        let inner: Vec<(i32, MoveMethod, Option<&str>)> = segments[1]
            .inner_boundaries
            .iter()
            .map(|b| (b.seq, b.method, b.anchor_item.as_deref()))
            .collect();
        assert_eq!(inner, vec![(2, MoveMethod::Transplant, Some("anchor-2"))]);

        let last = segments[2].boundary_before.as_ref().expect("s3 opened by a move");
        assert_eq!((last.seq, last.method), (3, MoveMethod::FreshWithHistory));
        assert!(segments[2].inner_boundaries.is_empty());
    }

    #[test]
    fn pending_and_rolled_back_moves_never_happened() {
        let mut moves = example();
        moves[1].status = MoveStatus::Pending;
        moves[2].status = MoveStatus::RolledBack;
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec!["s0 claude_code x /homes/a", "s1 claude_code@b y /homes/b"]
        );
        assert!(segments[1].inner_boundaries.is_empty());
    }

    #[test]
    fn rows_fold_by_seq_whatever_order_they_come_in() {
        let mut moves = example();
        moves.reverse();
        moves.swap(0, 1);
        assert_eq!(
            fold_segments(id("claude_code"), Some("x".into()), &moves),
            fold_segments(id("claude_code"), Some("x".into()), &example())
        );
    }

    #[test]
    fn a_conversation_that_never_moved_is_one_segment_with_no_store() {
        let segments = fold_segments(id("codex@work"), Some("thread-1".into()), &[]);
        assert_eq!(
            segments,
            vec![Segment {
                label: "s0".into(),
                instance: id("codex@work"),
                kind: AgentType::Codex,
                external_id: Some("thread-1".into()),
                store: None,
                boundary_before: None,
                inner_boundaries: Vec::new(),
            }]
        );
    }

    #[test]
    fn native_resume_changes_the_segments_instance_and_store_only() {
        let moves = vec![row(
            1,
            "resume_in_group",
            "codex",
            "codex@alt",
            ("t", "t"),
            ("/homes/a", "/homes/b"),
            MoveStatus::Committed,
        )];
        let segments = fold_segments(id("codex"), Some("t".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec!["s0 codex@alt t /homes/b"]
        );
        assert_eq!(segments[0].kind, AgentType::Codex);
        assert_eq!(segments[0].inner_boundaries[0].method, MoveMethod::ResumeInGroup);
    }

    #[test]
    fn an_unknown_method_reads_as_a_native_resume() {
        let mut moves = example();
        moves[0].method = "teleport".into();
        moves[0].reason = "whim".into();
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        // seq 1 no longer opens a segment: s0 continues on B, then C.
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].label, "s0");
        let inner: Vec<(i32, MoveMethod, MoveReason)> = segments[0]
            .inner_boundaries
            .iter()
            .map(|b| (b.seq, b.method, b.reason))
            .collect();
        assert_eq!(
            inner,
            vec![
                (1, MoveMethod::ResumeInGroup, MoveReason::Manual),
                (2, MoveMethod::Transplant, MoveReason::Manual),
            ]
        );
        assert_eq!(segments[1].label, "s3");
    }

    #[test]
    fn a_row_naming_a_bad_instance_is_skipped() {
        let mut moves = example();
        moves[1].to_instance = "nope@B".into();
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@b y /homes/b",
                "s3 claude_code@d z /homes/d",
            ]
        );
    }

    #[test]
    fn a_store_left_unnamed_is_taken_from_the_next_moves_from_store() {
        // The Transplant into C recorded no store: s1 stays on none until the
        // move out of it names the one it left.
        let mut moves = example();
        moves[1].to_store = None;
        moves[2].from_store = Some(store("claude_code@c", "/homes/c-left").to_json());
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@c y /homes/c-left",
                "s3 claude_code@d z /homes/d",
            ]
        );

        // Nothing to take it from: s0's only from_store doesn't parse, and
        // no move leaves the last segment.
        let mut moves = example();
        moves[0].from_store = Some("not json".into());
        moves[2].to_store = None;
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        assert_eq!(segments[0].store, None);
        assert_eq!(segments[1].store, Some(store("claude_code@c", "/homes/c")));
        assert_eq!(segments[2].store, None);
    }

    #[test]
    fn the_conversation_row_wins_for_the_last_segment() {
        // Folded from the rows' own start, with the row's current session.
        let segments = segments_of(id("claude_code@d"), Some("z2".into()), &example());
        assert_eq!(
            reads(&segments),
            vec![
                "s0 claude_code x /homes/a",
                "s1 claude_code@c y /homes/c",
                "s3 claude_code@d z2 /homes/d",
            ]
        );

        // A row on another instance than the fold ends on: resolve the row's.
        let segments = segments_of(id("claude_code@e"), None, &example());
        let last = segments.last().expect("a segment");
        assert_eq!(last.instance, id("claude_code@e"));
        assert_eq!(last.external_id.as_deref(), Some("z"));
        assert_eq!(last.store, None);

        // Never moved: the row is the original.
        let segments = segments_of(id("pi"), Some("p".into()), &[]);
        assert_eq!(reads(&segments), vec!["s0 pi p -"]);
    }

    fn paths(pairs: &[(&str, &Path)]) -> BTreeMap<String, PathBuf> {
        pairs
            .iter()
            .map(|(name, dir)| ((*name).to_owned(), dir.to_path_buf()))
            .collect()
    }

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn a_store_holds_its_kinds_resolved_locations_and_nothing_else() {
        let home = paths(&[
            ("PI_CODING_AGENT_DIR", Path::new("/homes/pi")),
            ("PI_CODING_AGENT_SESSION_DIR", Path::new("/homes/u/sessions")),
        ]);
        // The launch's own value (a `~` pi expands against the child's home)
        // never replaces the directory it resolved to; a credential and
        // another kind's variable never get in.
        let env_set = vars(&[
            ("PI_CODING_AGENT_SESSION_DIR", "~/sessions"),
            ("ANTHROPIC_API_KEY", "sk-secret"),
            ("CLAUDE_CONFIG_DIR", "/not/pi"),
        ]);
        let pi = SegmentStore::from_home(AgentType::Pi, &home, &env_set, &[]).expect("a store");
        assert_eq!(
            pi.env(),
            &vars(&[
                ("PI_CODING_AGENT_DIR", "/homes/pi"),
                ("PI_CODING_AGENT_SESSION_DIR", "/homes/u/sessions"),
            ])
        );
        let json = pi.to_json();
        assert!(!json.contains("sk-secret"), "{json}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            serde_json::json!({"env": {
                "PI_CODING_AGENT_DIR": "/homes/pi",
                "PI_CODING_AGENT_SESSION_DIR": "/homes/u/sessions",
            }})
        );
        assert_eq!(
            SegmentStore::from_json(AgentType::Pi, Some(&json)),
            Some(pi.clone())
        );
        assert_eq!(
            pi.to_agent_env(),
            AgentEnv::from_overrides(pi.env().clone())
        );
        assert_eq!(
            crate::parsers::pi::resolve_pi_sessions_dir_for_env(&pi.to_agent_env()),
            PathBuf::from("/homes/u/sessions")
        );
    }

    #[test]
    fn a_root_the_launch_cant_locate() {
        // Pi's session dir has a fallback: unset (never Codeg's own value),
        // so pi takes `sessions` under the agent dir.
        let home = paths(&[("PI_CODING_AGENT_DIR", Path::new("/homes/pi"))]);
        let pi = SegmentStore::from_home(AgentType::Pi, &home, &BTreeMap::new(), &[])
            .expect("a store");
        assert_eq!(
            pi.env(),
            &vars(&[
                ("PI_CODING_AGENT_DIR", "/homes/pi"),
                ("PI_CODING_AGENT_SESSION_DIR", ""),
            ])
        );
        assert_eq!(
            crate::parsers::pi::resolve_pi_sessions_dir_for_env(&pi.to_agent_env()),
            PathBuf::from("/homes/pi").join("sessions")
        );

        // No home to read from: no store, so the caller resolves the
        // instance instead of reading a default directory.
        for kind in [AgentType::Pi, AgentType::ClaudeCode, AgentType::OpenCode] {
            assert_eq!(
                SegmentStore::from_home(kind, &BTreeMap::new(), &BTreeMap::new(), &[]),
                None,
                "{kind:?}"
            );
        }
        // A Gemini home that isn't a `.gemini` directory can't be named.
        let odd = paths(&[("GEMINI_CLI_HOME", Path::new("/homes/g/profile"))]);
        assert_eq!(
            SegmentStore::from_home(AgentType::Gemini, &odd, &BTreeMap::new(), &[]),
            None
        );
        // A kind whose parser reads no location variable.
        assert_eq!(
            SegmentStore::from_home(AgentType::OpenClaw, &BTreeMap::new(), &BTreeMap::new(), &[]),
            Some(SegmentStore::default())
        );
    }

    #[test]
    fn a_stored_store_keeps_only_its_kinds_variables() {
        let raw = r#"{"env": {
            "CLAUDE_CONFIG_DIR": "/homes/c",
            "ANTHROPIC_API_KEY": "sk-secret",
            "HOME": "/elsewhere"
        }}"#;
        let claude = SegmentStore::from_json(AgentType::ClaudeCode, Some(raw)).expect("a store");
        assert_eq!(claude.env(), &vars(&[("CLAUDE_CONFIG_DIR", "/homes/c")]));
        // Read as another kind's, it names none of that kind's roots.
        assert_eq!(SegmentStore::from_json(AgentType::Codex, Some(raw)), None);
        // A root missing or empty: no store.
        for raw in ["{}", r#"{"env": {"CLAUDE_CONFIG_DIR": ""}}"#] {
            assert_eq!(
                SegmentStore::from_json(AgentType::ClaudeCode, Some(raw)),
                None,
                "{raw}"
            );
        }
        // A variable missing, not empty: the parser would inherit Codeg's own.
        for (kind, raw) in [
            (
                AgentType::OpenCode,
                r#"{"env": {"XDG_DATA_HOME": "/homes/x"}}"#,
            ),
            (
                AgentType::Pi,
                r#"{"env": {"PI_CODING_AGENT_DIR": "/homes/pi"}}"#,
            ),
        ] {
            assert_eq!(SegmentStore::from_json(kind, Some(raw)), None, "{raw}");
        }
        assert_eq!(
            SegmentStore::from_json(AgentType::OpenClaw, Some("{}")),
            Some(SegmentStore::default())
        );
        assert_eq!(SegmentStore::default().to_json(), "{}");
        for garbage in ["", "not json", "[1,2]", r#"{"env": 3}"#, r#"{"env": {"A": 1}}"#] {
            assert_eq!(
                SegmentStore::from_json(AgentType::OpenClaw, Some(garbage)),
                None,
                "{garbage:?}"
            );
        }
        assert_eq!(SegmentStore::from_json(AgentType::ClaudeCode, None), None);
    }

    const GEMINI_SESSION_ID: &str = "32c7d221-0553-46c8-ba50-e664719cae7f";

    /// A Gemini chat as Gemini CLI writes it under `<.gemini>/tmp/<alias>/chats`.
    const GEMINI_SESSION: &str = r#"{
  "sessionId": "32c7d221-0553-46c8-ba50-e664719cae7f",
  "projectHash": "abc",
  "startTime": "2026-03-02T04:30:20.796Z",
  "lastUpdated": "2026-03-02T04:33:13.631Z",
  "messages": [
    {
      "id": "u1",
      "timestamp": "2026-03-02T04:30:20.796Z",
      "type": "user",
      "content": [{"text": "hello"}]
    },
    {
      "id": "a1",
      "timestamp": "2026-03-02T04:33:13.631Z",
      "type": "gemini",
      "content": "hi",
      "model": "gemini-3.1-pro-preview"
    }
  ]
}"#;

    /// The session ids `store`'s kind's parser lists.
    fn listed(kind: AgentType, store: &SegmentStore) -> Vec<String> {
        crate::parsers::build_agent_parser(kind, &store.to_agent_env())
            .list_conversations()
            .expect("list the store")
            .into_iter()
            .map(|summary| summary.id)
            .collect()
    }

    /// `ResolvedLaunch.home` names Gemini's `.gemini` directory, and
    /// `GEMINI_CLI_HOME` is the directory above it: the parser joins
    /// `.gemini` on again.
    #[test]
    fn a_gemini_store_finds_the_session_its_launch_wrote() {
        let temp = tempfile::tempdir().expect("a temp dir");
        let account = temp.path().join("account");
        let gemini_home = account.join(".gemini");
        let alias = gemini_home.join("tmp").join("codeg");
        let chats = alias.join("chats");
        std::fs::create_dir_all(&chats).expect("create the chats dir");
        std::fs::write(alias.join(".project_root"), "/work/demo").expect("write the root");
        std::fs::write(
            chats.join("session-2026-03-02T04-30-32c7d221.json"),
            GEMINI_SESSION,
        )
        .expect("write the session");

        let home = paths(&[("GEMINI_CLI_HOME", gemini_home.as_path())]);
        let store = SegmentStore::from_home(AgentType::Gemini, &home, &BTreeMap::new(), &[])
            .expect("a store");
        assert_eq!(
            store.env(),
            &BTreeMap::from([(
                "GEMINI_CLI_HOME".to_owned(),
                account.to_string_lossy().into_owned()
            )])
        );
        assert_eq!(listed(AgentType::Gemini, &store), vec![GEMINI_SESSION_ID]);
        let stored = SegmentStore::from_json(AgentType::Gemini, Some(&store.to_json()));
        assert_eq!(stored.as_ref(), Some(&store));
    }

    /// An OpenCode database with one session (the tables and columns the
    /// parser reads, as `tests/parsers_snapshot.rs` builds them).
    fn write_opencode_db(path: &Path, session: &str) {
        let t0: i64 = 1_772_020_800_000;
        let conn = rusqlite::Connection::open(path).expect("open the database");
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, \
             title TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, \
             time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, \
             time_created INTEGER, data TEXT);",
        )
        .expect("create the tables");
        conn.execute(
            "INSERT INTO session (id, directory, title, time_created, time_updated) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![session, "/work/demo", "demo", t0, t0 + 4_000],
        )
        .expect("insert the session");
        let messages = [
            (
                format!("{session}-u"),
                t0 + 500,
                serde_json::json!({"role": "user", "time": {"created": t0 + 500}}),
                "hello",
            ),
            (
                format!("{session}-a"),
                t0 + 2_000,
                serde_json::json!({
                    "role": "assistant",
                    "modelID": "claude-sonnet-4-6",
                    "time": {"created": t0 + 2_000, "completed": t0 + 3_000},
                }),
                "hi",
            ),
        ];
        for (message, at, data, text) in messages {
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![message, session, at, data.to_string()],
            )
            .expect("insert a message");
            let part = serde_json::json!({"type": "text", "text": text}).to_string();
            conn.execute(
                "INSERT INTO part (id, message_id, time_created, data) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![format!("{message}-p"), message, at, part],
            )
            .expect("insert a part");
        }
    }

    /// `ResolvedLaunch.home` names OpenCode's `opencode` data dir, and
    /// `XDG_DATA_HOME` is the directory above it; the database the launch
    /// opens is recorded absolute, and an inherited `OPENCODE_DB` the launch
    /// removes stays removed.
    #[test]
    fn an_opencode_store_finds_the_database_its_launch_opened() {
        let temp = tempfile::tempdir().expect("a temp dir");
        let data_home = temp.path().join("data");
        let data_dir = data_home.join("opencode");
        std::fs::create_dir_all(&data_dir).expect("create the data dir");
        write_opencode_db(&data_dir.join("opencode.db"), "oc-default");
        write_opencode_db(&data_dir.join("alt.db"), "oc-alt");
        let home = paths(&[("XDG_DATA_HOME", data_dir.as_path())]);

        let removed = ["OPENCODE_DB".to_owned()];
        let store = SegmentStore::from_home(AgentType::OpenCode, &home, &BTreeMap::new(), &removed)
            .expect("a store");
        assert_eq!(
            store.env(),
            &BTreeMap::from([
                ("OPENCODE_DB".to_owned(), String::new()),
                (
                    "XDG_DATA_HOME".to_owned(),
                    data_home.to_string_lossy().into_owned()
                ),
            ])
        );
        assert_eq!(listed(AgentType::OpenCode, &store), vec!["oc-default"]);

        // A relative `OPENCODE_DB` is OpenCode's data dir's: recorded as the
        // absolute path it opened.
        let env_set = vars(&[("OPENCODE_DB", "alt.db")]);
        let store = SegmentStore::from_home(AgentType::OpenCode, &home, &env_set, &[])
            .expect("a store");
        assert_eq!(
            store.env().get("OPENCODE_DB"),
            Some(&data_dir.join("alt.db").to_string_lossy().into_owned())
        );
        assert_eq!(listed(AgentType::OpenCode, &store), vec!["oc-alt"]);
        let stored = SegmentStore::from_json(AgentType::OpenCode, Some(&store.to_json()));
        assert_eq!(stored.as_ref(), Some(&store));
    }

    #[test]
    fn a_boundary_is_an_item_of_its_segment() {
        let segments = fold_segments(id("claude_code"), Some("x".into()), &example());
        let opened = segments[1].boundary_before.as_ref().unwrap();
        let item = opened.item(&segments[1].label);
        assert_eq!(item.id.as_str(), "s1:move:1");
        assert_eq!(item.turn_id, None);
        assert_eq!(item.status, ItemStatus::Completed);
        assert_eq!(item.at, Some(at(101)));
        assert_eq!(
            item.body,
            ItemBody::SegmentBoundary {
                from_instance: id("claude_code"),
                to_instance: id("claude_code@b"),
                method: MoveMethod::FreshWithHandoff,
                reason: MoveReason::Manual,
                because: None,
                window: None,
                model: None,
            }
        );
        let inner = &segments[1].inner_boundaries[0];
        assert_eq!(inner.item_id(&segments[1].label).as_str(), "s1:move:2");
    }

    #[test]
    fn a_boundary_says_what_was_the_matter_and_what_it_goes_on_with() {
        let mut moves = example();
        moves[0].reason = "switched".into();
        moves[0].failure_code = Some("usage_limit".into());
        moves[0].window_id = Some("five_hour".into());
        moves[0].from_model = Some("opus".into());
        moves[0].to_model = Some("glm-5.2".into());
        // As an earlier build wrote it.
        moves[2].reason = "usage_limit_manual".into();
        let segments = fold_segments(id("claude_code"), Some("x".into()), &moves);
        let opened = segments[1].boundary_before.as_ref().unwrap();
        assert_eq!(opened.reason, MoveReason::Switched);
        assert_eq!(opened.because, Some(OutReason::UsageLimit));
        assert_eq!(opened.window.as_deref(), Some("five_hour"));
        assert_eq!(opened.model.as_deref(), Some("glm-5.2"));
        let last = segments[2].boundary_before.as_ref().unwrap();
        assert_eq!((last.reason, last.because), (MoveReason::Answered, None));
    }

    #[test]
    fn a_session_opened_again_where_it_was_shows_nothing() {
        let again = |seq, reason: &str| conversation_instance_move::Model {
            reason: reason.to_owned(),
            ..row(
                seq,
                "resume_in_group",
                "codex",
                "codex",
                ("t", "t"),
                ("/homes/a", "/homes/a"),
                MoveStatus::Committed,
            )
        };
        let moves = [again(1, "reopened"), again(2, "source_changed")];
        let segments = fold_segments(id("codex"), Some("t".into()), &moves);
        assert_eq!(reads(&segments), vec!["s0 codex t /homes/a"]);
        let shown: Vec<i32> = segments[0].inner_boundaries.iter().map(|b| b.seq).collect();
        assert_eq!(shown, [2]);
    }
}
