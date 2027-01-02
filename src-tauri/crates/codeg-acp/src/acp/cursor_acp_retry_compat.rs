//! Version-gated compatibility patch for Cursor ACP sessions that omit
//! `enableAgentRetries` from `agentClient.run` options (see `agent-session.ts`).
//!
//! Cursor's ACP entry point builds its run options WITHOUT the flag, while the
//! TUI/headless path sets it from `retry-helpers.ts`'s `w5(action.case)`. The
//! run loop reads it as `null!==(g=_.enableAgentRetries)&&void 0!==g&&g` and
//! gates EVERY retry branch on `enableAgentRetries || endlessRetries`, so an
//! ACP session gets `undefined` -> `false` -> zero retries: the first transport
//! blip, stall or retryable server error ends the turn outright, where the TUI
//! would retry it (10 transport attempts / 3 server attempts). There is no
//! CLI flag, config key or env var that reaches the flag from outside, which
//! is why this is a bundle patch rather than a launch-argument change.
//!
//! This is NOT a regression in one release — `2026.08.11-e8db854` omits the
//! flag too — but the patch stays pinned to versions a maintainer has actually
//! triaged ([`TRIAGED_AFFECTED_VERSIONS`], kept honest by
//! `pinned_cursor_version_is_triaged`).
//!
//! # Why the splice is derived instead of transcribed
//!
//! Cursor regenerates its minified identifiers on every build, and — this is
//! the part that cost us — **per platform archive of the SAME version**. In
//! `2026.09.15-d2fe57e` the two statements before the run options are
//!
//! ```text
//! darwin: …,b=(0,S.K)({modelDetails:m,requestedModel:g}),y=new c.ConversationAction({action:{case:"userMessageAction",value:d}}),M=Object.assign(…
//! linux : …,y=(0,S.K)({modelDetails:m,requestedModel:g}),b=new c.ConversationAction({action:{case:"userMessageAction",value:d}}),k=Object.assign(…
//! ```
//!
//! — `y` and `b` are swapped. The bytes this patch anchors on are identical on
//! both, so a table keyed on the version alone matched the Linux bundle and
//! spliced in `y.action.case`, where `y` is the model-request struct with no
//! `action` at all: every single Cursor turn on Linux died with
//! `TypeError: Cannot read properties of undefined (reading 'case')` before
//! the request ever left the process.
//!
//! `2026.09.18-9a7762b` rules out reading that as a two-way darwin/linux split:
//! its **windows/x64** archive takes the action local from one side and the
//! object-assign local from the other (`y=new …ConversationAction(…),k=Object
//! .assign(…`), where darwin is `y`/`M` and linux is `b`/`k`. The minifier
//! numbers each archive independently, so the only safe assumption is that
//! EVERY local is per-archive — which is what deriving them buys.
//! `2026.09.26-dd393fe` then moved linux's action local from `b` to `y`, so all
//! six of its archives happen to agree on `y`; one build agreeing is not a
//! pattern to hard-code either.
//!
//! `2026.09.28-64d2043` changed more than the locals: Cursor's build moved from
//! ES2017 to ES2020 output. The run options stopped being an
//! `Object.assign(Object.assign({…},…),{…})` chain and became a single object
//! literal with a spread (`w={conversationId:…,...(0,S.U)({…}),
//! onConnectionStateChange:…}`), `null==g?void 0:g.maxMode` became
//! `h?.maxMode`, and the minifier now renames exports as well as locals
//! (`(0,w.debugLog)` is `(0,I.cY)`). Nothing else moved: the flag is still
//! absent, and the run loop still reads it as `d.enableAgentRetries??!1` and
//! retries only when that or `endless` is set. So the patch still applies; the
//! anchor and the declarator check accept both outputs. `2026.10.01-14929f9`
//! ships that ES2020 statement byte for byte, in all six archives.
//!
//! `2026.10.14-0f9edde` still ships it byte for byte, in all six archives, but
//! changes what the options are used for. Every action `agent-session.ts` runs
//! goes through one closure (`E=e=>this.sharedServices.agentClient.run(t,…,e,
//! …,w)`), and the completion drain at the end of a prompt hands that closure
//! its follow-up `backgroundTaskCompletionAction`s, with the same run options.
//! Until this build the drain ran only for a client that negotiated
//! `subagents`, which codeg never does. Now it also runs for every shell the
//! model asked to watch (a shell call carrying an `outputNotification`
//! pattern), whatever the client negotiated. A policy written into the options
//! is evaluated once, for the user message, so each follow-up would inherit
//! its `true`, where the TUI, which builds its options per action
//! (`enableAgentRetries:(0,E.w5)(n)` with `n=t.action.case`), answers `false`.
//! The closure therefore gets a second splice that re-evaluates the policy for
//! the action it is handed ([`follow_up_policy_prefix`]). `2026.10.14-941492e`,
//! a second build of the same day, ships the options statement and the closure
//! byte for byte, in all six archives. `2026.10.16-e3cb207` still ships the
//! options statement byte for byte in all six; its closure differs only in its
//! name, which is now `F` in every archive. `2026.10.18-ea085cb` still ships
//! the options statement byte for byte in all six; its closure is named `E` in
//! the darwin/x64 archive and `F` in the other five, and is otherwise the same.
//! `2026.10.19-6bbf2c4` still ships the options statement byte for byte in all
//! six, and its closure is `F` in all six and otherwise the same.
//! `2026.10.22-27dcf5f` renames locals the statement reads: the headers module
//! is `M` where it was `P` in all six archives, and on darwin/x64 the spread
//! helper's module is `y` and `onErrorNotRetried`'s is `S`, the reverse of the
//! other five. Its closure is `q` in all six, passing its tools as `P`, and is
//! otherwise the same. `2026.11.05-86047df` ships that statement and that
//! closure byte for byte as 27dcf5f's darwin/arm64 archive does, now in all
//! six archives: darwin/x64 no longer swaps the two modules.
//! `2026.11.11-b912975` names the headers module `T` in all six archives and
//! keeps 86047df's closure byte for byte. `2026.11.13-eacade1` ships that
//! statement byte for byte in five archives; on darwin/x64 the headers module
//! is `M` again. Its closure is `U` on darwin/arm64 and `F` in the other five,
//! and darwin/x64 passes its tools as `T` where the others pass `P`.
//!
//! `2026.12.23-045d656` comes out of a different minifier. The statement and
//! the closure say the same, but no name survives: callback parameters are no
//! longer `e` (`onConnectionStateChange:he=>{…}`), the comparisons are printed
//! the way they are written (`he.state==="reconnecting"`, where every earlier
//! build has `"reconnecting"===e.state`), and most locals have two letters. It
//! also swaps two of them between archives again: the action is `Ae` and the
//! model request `Pe` in five, and the other way round on darwin/x64. The
//! anchor takes either order of the comparison and any parameter name.
//!
//! `2026.12.29-c9d2c23` keeps that minifier's form and names the options `$e`,
//! in all six archives. `$` is part of a JavaScript name but not of `\w`, so
//! every pattern here spells a name `[\w$]+`: read as `e`, the options were not
//! the ones the closure passes, and the closure stayed without its splice.
//!
//! So nothing about the splice is transcribed by hand any more:
//!
//!   * the anchor ([`RUN_OPTIONS_ANCHOR`]) is matched structurally, with the
//!     module-level identifiers it prints left as wildcards — one pattern now
//!     covers every generation, and the matched bytes are never rewritten,
//!     only inserted in front of;
//!   * the `ConversationAction` local the policy reads is looked up **in the
//!     very bundle being patched** ([`ACTION_LOCAL_DECL`]), so it cannot
//!     disagree with it;
//!   * the closure's parameter and the options it passes are read off the
//!     closure itself ([`RUN_CLOSURE`]), so both names are in scope where the
//!     second splice lands, and the options must be the ones the first splice
//!     went into;
//!   * and the injected expressions are written so that reading the WRONG
//!     local still cannot throw ([`retry_policy_expression`]) — the worst case
//!     is upstream's policy not being consulted, never a dead session.
//!
//! [`repair_range`] additionally rewrites the earlier hand-transcribed splice
//! wherever it is already on disk: those installs answer "already fixed" to the
//! marker check, so without it a broken bundle would stay broken until the user
//! cleared the agent cache.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use regex::Regex;

use crate::acp::error::AcpError;

const CURSOR_AGENT_ID: &str = "cursor";

/// Cursor agent-cli versions whose ACP chunk was inspected and found to omit
/// `enableAgentRetries` from the `agentClient.run` options.
///
/// Versions only — the splice itself is derived from the bundle (see the module
/// docs), so an entry here says "a maintainer opened this release and the flag
/// really is missing", nothing more. Older entries stay: an install extracted
/// from one of those archives is still on disk and still needs patching.
const TRIAGED_AFFECTED_VERSIONS: &[&str] = &[
    "2026.09.02-c22c1a3",
    "2026.09.10-fd3934a",
    "2026.09.15-d2fe57e",
    "2026.09.18-9a7762b",
    "2026.09.26-dd393fe",
    "2026.09.28-64d2043",
    "2026.10.01-14929f9",
    "2026.10.14-0f9edde",
    "2026.10.14-941492e",
    "2026.10.16-e3cb207",
    "2026.10.18-ea085cb",
    "2026.10.19-6bbf2c4",
    "2026.10.22-27dcf5f",
    "2026.11.05-86047df",
    "2026.11.11-b912975",
    "2026.11.13-eacade1",
    "2026.11.22-e9042b2",
    "2026.11.30-6facbbb",
    "2026.12.02-5c6ebdc",
    "2026.12.04-3564be9",
    "2026.12.10-bbb5732",
    "2026.12.14-b001b4d",
    "2026.12.15-99da7c2",
    "2026.12.23-045d656",
    "2026.12.29-c9d2c23",
];

/// Cursor agent-cli versions whose bundle was inspected and found to already
/// pass `enableAgentRetries` on the ACP path (upstream fixed it, or the code
/// moved). Kept beside [`TRIAGED_AFFECTED_VERSIONS`] so the triage test can
/// tell "checked, nothing to do" apart from "nobody has looked at this pin
/// yet".
///
/// Read only by `pinned_cursor_version_is_triaged`, but it belongs next to
/// [`TRIAGED_AFFECTED_VERSIONS`] — that pair is the triage record a maintainer
/// bumping the Cursor pin has to update.
#[allow(dead_code)]
const UNAFFECTED_VERSIONS: &[&str] = &[];

const AGENT_SESSION_MODULE: &str = "\"./src/acp/agent-session.ts\"";

/// The `agentClient.run` options tail as it appears WITHOUT the flag, in every
/// output Cursor's build has produced.
///
/// The first group is the bytes that open the tail, and the policy is inserted
/// right after them, in front of `onConnectionStateChange`, without rewriting a
/// single matched byte. They are `)),{` in the ES2017 output (through
/// `2026.09.26-dd393fe`), where the handlers are the last `Object.assign`
/// argument, and `),` in the ES2020 output (from `2026.09.28-64d2043`), where
/// they follow a spread in one object literal.
///
/// The state comparisons are `"reconnecting"===e.state` through
/// `2026.12.15-99da7c2` and `he.state==="reconnecting"` from
/// `2026.12.23-045d656`, whose minifier also names the callbacks' parameters
/// freely.
///
/// Every identifier Cursor's minifier owns is a wildcard (`[\w$]+`: a name may
/// hold a `$`, which `\w` leaves out): the debug-log callee
/// (`S.debugLog` in the September 2 generation, `w.debugLog` from September 15,
/// `I.cY` once exports were minified too) and the `onErrorNotRetried` module
/// (`P` → `I` → `y`) and its export. What is pinned is the shape — two
/// debug-log calls with Cursor's own connection-state strings, and an
/// `onErrorNotRetried` handler that forwards `this.sharedServices
/// .configProvider` — which is specific enough that it occurs exactly once in
/// the ACP chunk, and [`plan_splice`] refuses to touch a bundle where it does
/// not.
const RUN_OPTIONS_ANCHOR: &str = concat!(
    r#"(\)\),\{|\),)onConnectionStateChange:[\w$]+=>\{"#,
    r#"(?:"reconnecting"===[\w$]+\.state|[\w$]+\.state==="reconnecting")\?"#,
    r#"\(0,([\w$]+\.[\w$]+)\)\("Connection state: reconnecting"\):"#,
    r#"(?:"connected"===[\w$]+\.state|[\w$]+\.state==="connected")&&"#,
    r#"\(0,([\w$]+\.[\w$]+)\)\("Connection state: connected"\)\},"#,
    r#"onErrorNotRetried:[\w$]+=>\{\(0,[\w$]+\.[\w$]+\)\("#,
    r#"\{configProvider:this\.sharedServices\.configProvider,info:[\w$]+\}\)\}\}"#,
);

/// The declarator that starts building the run options the policy lands in:
/// `M=Object.assign(Object.assign({conversationId:…` in the ES2017 output,
/// `w={conversationId:…` in the ES2020 one. Finding it between the action's
/// declarator and the insertion point is what says both sit in one declarator
/// list (see [`declaration_reaches`]); the local it captures is the object the
/// follow-up splice has to write to (see [`run_options_local`]).
const RUN_OPTIONS_DECL: &str = r"([\w$]+)=(?:Object\.assign\()*\{conversationId:";

/// The closure every action of a prompt is run through, from the builds that
/// carry the completion drain: `E=e=>this.sharedServices.agentClient.run(t,…,
/// e,…,w)` in `2026.10.01-14929f9` and both `2026.10.14` builds (darwin/arm64
/// names it `E` and the other archives `F`; windows passes its tools as `M`),
/// `F` in every archive of `2026.10.16-e3cb207`, `E` on darwin/x64 but `F`
/// elsewhere in `2026.10.18-ea085cb`, `F` in every archive of
/// `2026.10.19-6bbf2c4`, `q` in every archive of `2026.10.22-27dcf5f`,
/// `2026.11.05-86047df` and `2026.11.11-b912975`, and `U` on darwin/arm64 but
/// `F` elsewhere in `2026.11.13-eacade1` (darwin/x64 passing its tools as `T`),
/// `O` in every archive of `2026.11.22-e9042b2`, `2026.11.30-6facbbb`,
/// `2026.12.02-5c6ebdc` and `2026.12.04-3564be9`, `_` in every archive of
/// `2026.12.10-bbb5732`, `2026.12.14-b001b4d` and `2026.12.15-99da7c2`,
/// `Ce=he=>…` in every archive of `2026.12.23-045d656`, and `we=me=>…` in
/// `2026.12.29-c9d2c23` (`Se` on windows).
/// The drain reuses it for follow-ups, run options and all.
///
/// Captures the parameter, the follow-up splice when one is already there, and
/// the argument list. Every argument in those builds is a local, a member or an
/// argument-less call, so a list holding anything else is not matched, and the
/// closure is then left alone rather than parsed. Requiring the call to follow
/// `=>` directly (or through this patch's own prefix) is what keeps an earlier,
/// unrelated arrow function from being taken for it.
const RUN_CLOSURE: &str = concat!(
    r"([\w$]+)=>(void\([\w$]+\.enableAgentRetries=[^;]*?\)\|\|)?",
    r"this\.sharedServices\.agentClient\.run\(((?:[^()]|\(\))*)\)",
);

/// Declarator that binds the `ConversationAction` the run options are built
/// for. Its local is the one thing the injected policy has to name, so it is
/// read out of the bundle rather than remembered.
const ACTION_LOCAL_DECL: &str =
    r#"([\w$]+)=new [\w$]+\.ConversationAction\(\{action:\{case:"userMessageAction""#;

/// codeg's own earlier splice, which named the local from a table instead of
/// from the bundle. Matched so the wrong-local installs it left behind can be
/// repaired in place; see [`repair_range`].
const LEGACY_CODEG_POLICY: &str = concat!(
    r#"enableAgentRetries:"shellCommandAction"!==(\w+)\.action\.case"#,
    r#"&&"backgroundTaskCompletionAction"!==(\w+)\.action\.case"#,
    r#"&&"goalContinuationAction"!==(\w+)\.action\.case,"#,
);

/// Marker written by this patch or upstream fixes.
const ENABLE_AGENT_RETRIES_MARKER: &str = "enableAgentRetries:";

/// How far back from the run options the `ConversationAction` declarator may
/// sit and still be believed to be the same statement list. It is 356 bytes in
/// every archive of every ES2017 build and 314 in the ES2020 one; the bound is
/// loose enough to survive a field being added between them and tight enough
/// that a match from an unrelated method cannot qualify.
const MAX_DECL_DISTANCE: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatPatchStatus {
    NotApplicable,
    AlreadyFixed,
    Applied,
    /// An earlier codeg splice was found and rewritten against the local this
    /// bundle actually declares. Distinct from [`Self::Applied`] only so the
    /// log says which of the two happened.
    Repaired,
    PatternMismatch,
}

impl CompatPatchStatus {
    pub fn log_label(self) -> &'static str {
        match self {
            Self::NotApplicable => "NOT_APPLICABLE",
            Self::AlreadyFixed => "ALREADY_FIXED",
            Self::Applied => "APPLIED",
            Self::Repaired => "REPAIRED",
            Self::PatternMismatch => "PATTERN_MISMATCH",
        }
    }

    /// Outcomes that leave the bundle carrying a correct policy. Used by the
    /// memo to decide what is settled.
    fn is_success(self) -> bool {
        matches!(self, Self::Applied | Self::Repaired | Self::AlreadyFixed)
    }
}

fn run_options_anchor() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(RUN_OPTIONS_ANCHOR).expect("run-options anchor is a valid regex"))
}

fn action_local_decl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(ACTION_LOCAL_DECL).expect("action-local pattern is a valid regex"))
}

fn run_options_decl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(RUN_OPTIONS_DECL).expect("run-options declarator is a valid regex")
    })
}

fn run_closure() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(RUN_CLOSURE).expect("run closure is a valid regex"))
}

fn legacy_codeg_policy() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(LEGACY_CODEG_POLICY).expect("legacy policy is a valid regex"))
}

/// The inlined equivalent of upstream's `w5(<action>.case)`, whose body in
/// these bundles is exactly
/// `function u(e){return"shellCommandAction"!==e&&"backgroundTaskCompletionAction"!==e&&"goalContinuationAction"!==e}`,
/// guarded so that it cannot throw.
///
/// `agent-session.ts` has a single `agentClient.run` call site, and the action
/// these options are built for is always the turn's `userMessageAction`, so
/// the policy written here is always `true`. In the builds that carry the
/// completion drain, the call is wrapped in a closure that the drain reuses,
/// options and all, for `backgroundTaskCompletionAction` follow-ups that `w5`
/// answers `false`; those builds also get [`follow_up_policy_prefix`], which
/// re-evaluates the policy for each action the closure is handed. The policy is
/// written out rather than as a bare `true` so that a bundle which later builds
/// these options for another action still gets upstream's answer.
///
/// The `!(l&&l.action)||…` guard is what keeps a misread local survivable. `l`
/// is always a declared binding — it is read off a declarator in the same
/// statement list, so it can never be a `ReferenceError` — and if it ever turns
/// out to be some other object, the expression falls back to `true` (retries
/// on, which is the TUI's answer for a user message) instead of dereferencing
/// `undefined`. That is the difference between "the policy was not consulted"
/// and the dead Linux sessions this guard exists to make impossible.
fn retry_policy_expression(action_local: &str) -> String {
    format!("enableAgentRetries:{},", retry_policy_value(action_local))
}

/// The policy itself, reading the action bound to `action`; see
/// [`retry_policy_expression`] for why it is guarded the way it is.
fn retry_policy_value(action: &str) -> String {
    format!(
        "!({action}&&{action}.action)\
         ||\"shellCommandAction\"!=={action}.action.case\
         &&\"backgroundTaskCompletionAction\"!=={action}.action.case\
         &&\"goalContinuationAction\"!=={action}.action.case"
    )
}

/// The splice for the closure every action of a prompt is run through
/// ([`RUN_CLOSURE`]), inserted in front of its `agentClient.run(` call: before
/// each run it sets the flag on the shared run options from the action that run
/// is for. The user message gets the same `true` the options splice gave it;
/// a follow-up the completion drain hands the closure gets `w5`'s `false`, as it
/// does in the TUI.
///
/// Both names come off the closure itself: `action` is its parameter and
/// `options` the last argument it passes to `run`, so neither can be an
/// undeclared identifier where this lands. Writing to the shared object is
/// safe because the closure is the only thing that runs with it and its runs
/// never overlap: the user message's run is awaited before the drain starts,
/// and the drain awaits each follow-up before the next. `void(…)||` keeps it a
/// single insertion in front of bytes that are left as they are.
fn follow_up_policy_prefix(options: &str, action: &str) -> String {
    format!(
        "void({options}.enableAgentRetries={})||",
        retry_policy_value(action)
    )
}

/// What [`plan_splice`] worked out about a bundle: the byte range to replace
/// (empty for a plain insertion) and the local the policy must read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BundleSplice {
    range: std::ops::Range<usize>,
    action_local: String,
    /// Where the action's declarator starts; the run options are declared
    /// between it and `range`.
    decl_start: usize,
    /// True when `range` covers an earlier codeg splice being rewritten.
    repair: bool,
}

/// What [`plan_follow_up`] found for the closure the completion drain reuses.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FollowUpPlan {
    /// No such closure: the builds before the drain call `run` directly.
    Absent,
    /// The closure already carries [`follow_up_policy_prefix`].
    Present,
    /// Insert `text` at byte `at`, in front of the `run` call.
    Insert { at: usize, text: String },
    /// A closure is there but not one this patch can vouch for (two of them,
    /// different options, an action that is not passed on, someone else's
    /// prefix): leave it as it is.
    Unrecognised,
}

/// The local bound to the `ConversationAction`, and where it is declared.
///
/// Requires the declarator to be UNIQUE in the chunk — it is, in every
/// archive of every triaged build (one `agentClient.run` call site, one
/// action). Uniqueness is what turns "this is the local the run options are
/// built for" into a fact rather than a choice between candidates;
/// [`declaration_reaches`] then checks it actually reaches the splice point.
fn unique_action_local(content: &str) -> Option<(usize, String)> {
    let mut matches = action_local_decl().captures_iter(content);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let whole = first.get(0)?;
    // The pattern also matches the last segment of a member-expression target:
    // `this.action=new c.ConversationAction({…})` would hand back `action`,
    // which is not a binding at all. Naming it in the policy is the one misread
    // the injected guard cannot survive — an undeclared identifier throws
    // before `!(L&&L.action)` ever runs — so a leading `.` disqualifies it.
    if content.as_bytes()[..whole.start()].last() == Some(&b'.') {
        return None;
    }
    Some((whole.start(), first.get(1)?.as_str().to_string()))
}

/// Whether a local declared at `decl_start` is still in scope, and still in the
/// same statement list, at `use_at`.
///
/// Three conditions, and the third is the one that matters. It is declared
/// before the use and close to it; the run-options object is being built out of
/// the same declarator list ([`RUN_OPTIONS_DECL`] between the two); and no block
/// or call the declarator sits inside has CLOSED before the use
/// ([`no_enclosing_scope_closes`]). Without the last one a
/// `ConversationAction` built inside some nested callback would be accepted and
/// the policy would name a binding that does not exist at the splice point —
/// the one misread the injected expression's own guard cannot survive, because
/// an undeclared identifier throws before any of it runs.
fn declaration_reaches(content: &str, decl_start: usize, use_at: usize) -> bool {
    if decl_start >= use_at || use_at - decl_start > MAX_DECL_DISTANCE {
        return false;
    }
    let Some(between) = content.get(decl_start..use_at) else {
        return false;
    };
    run_options_decl().is_match(between) && no_enclosing_scope_closes(between)
}

/// True when nothing in `between` closes a brace or paren it did not open.
///
/// A running depth that dips below zero means the text walked out of a block
/// (or an argument list) that was already open at the declarator — i.e. the
/// declarator is nested inside something the insertion point is not. Contents
/// of string and template literals are skipped so a brace inside a message
/// cannot move the count.
///
/// Regular-expression literals are NOT tracked: telling `/` apart from division
/// needs a parser. Usually that only costs a refusal, but it is not a one-way
/// error — a regex holding an unpaired quote opens a bogus string state, and
/// every brace until the next matching quote then goes uncounted, which can
/// make this ACCEPT a declarator it should have rejected. What keeps that from
/// mattering is [`TRIAGED_AFFECTED_VERSIONS`]: no bundle reaches here until
/// someone has opened it and checked the shape by hand.
fn no_enclosing_scope_closes(between: &str) -> bool {
    let mut braces: i32 = 0;
    let mut parens: i32 = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for byte in between.bytes() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == open {
                quote = None;
            }
            continue;
        }
        match byte {
            b'"' | b'\'' | b'`' => quote = Some(byte),
            b'{' => braces += 1,
            b'}' => braces -= 1,
            b'(' => parens += 1,
            b')' => parens -= 1,
            _ => {}
        }
        if braces < 0 || parens < 0 {
            return false;
        }
    }
    true
}

/// The range of an earlier codeg splice, when the bundle carries one.
///
/// Matched by its exact shape rather than by the marker, so a splice upstream
/// wrote (`enableAgentRetries:(0,w5.w5)(…)`) is never mistaken for ours and
/// rewritten. Requires uniqueness for the same reason [`unique_action_local`]
/// does, and requires the three locals the old policy reads to agree — a
/// half-rewritten splice is not something to rewrite the rest of.
fn repair_range(content: &str) -> Option<std::ops::Range<usize>> {
    let mut matches = legacy_codeg_policy().captures_iter(content);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let (a, b, c) = (first.get(1)?, first.get(2)?, first.get(3)?);
    if a.as_str() != b.as_str() || b.as_str() != c.as_str() {
        return None;
    }
    let whole = first.get(0)?;
    Some(whole.start()..whole.end())
}

/// Where the policy goes and what it must name, or `None` when this is not a
/// bundle we recognise well enough to touch.
fn plan_splice(content: &str) -> Option<BundleSplice> {
    let (decl_start, action_local) = unique_action_local(content)?;

    // Repair first: an install carrying codeg's earlier splice no longer has
    // the bare anchor to insert at, and its marker would otherwise read as
    // "already fixed".
    if let Some(range) = repair_range(content) {
        if !declaration_reaches(content, decl_start, range.start) {
            return None;
        }
        return Some(BundleSplice {
            range,
            action_local,
            decl_start,
            repair: true,
        });
    }

    let mut anchors = run_options_anchor().captures_iter(content);
    let anchor = anchors.next()?;
    if anchors.next().is_some() {
        return None;
    }
    // The two debug-log calls have to name the same callee; if they do not,
    // this is not the statement the pattern was written against.
    if anchor.get(2)?.as_str() != anchor.get(3)?.as_str() {
        return None;
    }
    // Right after the opening bytes, in front of `onConnectionStateChange`.
    let insert_at = anchor.get(1)?.end();
    if !declaration_reaches(content, decl_start, insert_at) {
        return None;
    }
    // Options that already carry the flag are not ours to add to: a second
    // key would silently override upstream's. The anchor alone cannot rule
    // that out, because the ES2020 opening `),` is also how a flag written in
    // front of `onConnectionStateChange` ends (`…(f.action.case),`).
    if content
        .get(decl_start..anchor.get(0)?.end())?
        .contains(ENABLE_AGENT_RETRIES_MARKER)
    {
        return None;
    }
    Some(BundleSplice {
        range: insert_at..insert_at,
        action_local,
        decl_start,
        repair: false,
    })
}

/// The local the run options are bound to: the one run-options declarator
/// between the action's declarator and the splice point, so the object the
/// first splice went into. `None` when there is not exactly one, or when its
/// name is the tail of a member expression (`.w=`).
fn run_options_local(content: &str, decl_start: usize, splice_at: usize) -> Option<String> {
    let between = content.get(decl_start..splice_at)?;
    let mut decls = run_options_decl().captures_iter(between);
    let first = decls.next()?;
    if decls.next().is_some() {
        return None;
    }
    let name = first.get(1)?;
    if content.as_bytes()[..decl_start + name.start()].last() == Some(&b'.') {
        return None;
    }
    Some(name.as_str().to_string())
}

/// The run-options local of a bundle that already carries this patch's options
/// splice, which [`plan_splice`] declines because the flag is there. Installs
/// patched before the follow-up splice existed are exactly that, and still need
/// it. `None` when the flag in the bundle is not ours, or is not where ours
/// would be.
fn own_splice_options_local(content: &str) -> Option<String> {
    let (decl_start, action_local) = unique_action_local(content)?;
    let policy = retry_policy_expression(&action_local);
    let mut found = content.match_indices(&policy);
    let (at, _) = found.next()?;
    if found.next().is_some() || !declaration_reaches(content, decl_start, at) {
        return None;
    }
    // Ours opens a property: the splice goes in right after `),` (ES2020) or
    // `)),{` (ES2017). Text that merely ends in the same bytes, such as an
    // `xenableAgentRetries:` key, is not it.
    if !matches!(content.as_bytes()[..at].last(), Some(b',') | Some(b'{')) {
        return None;
    }
    run_options_local(content, decl_start, at)
}

/// Where [`follow_up_policy_prefix`] goes in the closure the completion drain
/// reuses ([`RUN_CLOSURE`]).
///
/// The closure must be UNIQUE, pass its own parameter to `run` (that is the
/// action), and pass `options_local` last (the run options the options splice
/// went into). The prefix names only those two, both read off the closure, so
/// both are in scope where it lands.
fn plan_follow_up(content: &str, options_local: &str) -> FollowUpPlan {
    let mut closures = run_closure().captures_iter(content);
    let Some(closure) = closures.next() else {
        return FollowUpPlan::Absent;
    };
    if closures.next().is_some() {
        return FollowUpPlan::Unrecognised;
    }
    let Some(param) = closure.get(1) else {
        return FollowUpPlan::Unrecognised;
    };
    // The call has to be the arrow's whole body for the prefix to wrap exactly
    // it. Followed by `,` `;` `)` or `}` it is; followed by anything else it is
    // the left operand of something, and some operators (`??`) cannot even
    // share an expression with the prefix's `||` unparenthesized, which would
    // turn the chunk into a SyntaxError and every session into a dead one.
    let Some(whole) = closure.get(0) else {
        return FollowUpPlan::Unrecognised;
    };
    if !matches!(
        content.as_bytes().get(whole.end()),
        Some(b',') | Some(b';') | Some(b')') | Some(b'}')
    ) {
        return FollowUpPlan::Unrecognised;
    }
    let args: Vec<&str> = closure
        .get(3)
        .map_or("", |args| args.as_str())
        .split(',')
        .collect();
    if args.last() != Some(&options_local) || !args.contains(&param.as_str()) {
        return FollowUpPlan::Unrecognised;
    }
    let text = follow_up_policy_prefix(options_local, param.as_str());
    match closure.get(2) {
        None => FollowUpPlan::Insert {
            at: param.end() + "=>".len(),
            text,
        },
        Some(existing) if existing.as_str() == text => FollowUpPlan::Present,
        Some(_) => FollowUpPlan::Unrecognised,
    }
}

/// Apply the compatibility patch when `platform_dir` holds a managed Cursor
/// install for a known-affected version.
///
/// Idempotent, and best-effort by design: every way of not recognising the
/// bundle collapses to `PatternMismatch`, which leaves Cursor's bytes exactly
/// as shipped. Callers deliberately ignore the status — an unpatched agent is
/// the status quo (fewer retries), while refusing to launch over a failed
/// patch would turn a reliability nicety into an outage.
///
/// Re-reads the bundle on every call; the process-wide entry points
/// ([`maybe_apply_for_agent`] / [`apply_after_install_for_agent`]) are the ones
/// that bound that cost.
pub fn maybe_apply(platform_dir: &Path, version: &str) -> CompatPatchStatus {
    let normalized = normalize_version_label(version);
    if !TRIAGED_AFFECTED_VERSIONS.contains(&normalized.as_str()) {
        return CompatPatchStatus::NotApplicable;
    }

    let dist_package = platform_dir.join("dist-package");
    if !dist_package.is_dir() {
        log_status(CompatPatchStatus::PatternMismatch, &normalized, None);
        return CompatPatchStatus::PatternMismatch;
    }

    let bundle_path = match find_agent_session_bundle(&dist_package) {
        Some(path) => path,
        None => {
            log_status(CompatPatchStatus::PatternMismatch, &normalized, None);
            return CompatPatchStatus::PatternMismatch;
        }
    };

    let content = match std::fs::read_to_string(&bundle_path) {
        Ok(content) => content,
        Err(err) => {
            tracing::warn!(target: "codeg_lib::acp::cursor_acp_retry_compat", 
                "Cursor ACP retry compatibility patch: read failed (version={}, bundle={}, err={})",
                normalized,
                bundle_path.display(),
                err
            );
            log_status(
                CompatPatchStatus::PatternMismatch,
                &normalized,
                Some(&bundle_path),
            );
            return CompatPatchStatus::PatternMismatch;
        }
    };

    if !content.contains(AGENT_SESSION_MODULE) {
        log_status(
            CompatPatchStatus::PatternMismatch,
            &normalized,
            Some(&bundle_path),
        );
        return CompatPatchStatus::PatternMismatch;
    }

    // The options splice first: planned here, already ours (an install patched
    // before the follow-up splice existed), or a flag that is not ours to touch.
    let (base, options_local, status) = match plan_splice(&content) {
        Some(plan) => {
            let policy = retry_policy_expression(&plan.action_local);
            let mut patched = String::with_capacity(content.len() + policy.len());
            patched.push_str(&content[..plan.range.start]);
            patched.push_str(&policy);
            patched.push_str(&content[plan.range.end..]);
            if patched == content {
                log_status(
                    CompatPatchStatus::PatternMismatch,
                    &normalized,
                    Some(&bundle_path),
                );
                return CompatPatchStatus::PatternMismatch;
            }
            let options_local = run_options_local(&content, plan.decl_start, plan.range.start);
            let status = if plan.repair {
                CompatPatchStatus::Repaired
            } else {
                CompatPatchStatus::Applied
            };
            (Cow::Owned(patched), options_local, status)
        }
        // A flag that is already there and is not ours is upstream's: leave it.
        // Unless it IS ours and we simply could not plan the rewrite — then the
        // bundle is carrying the broken wrong-local splice, and calling that
        // "already fixed" would both log a lie and let the memo settle on it.
        // Report the mismatch instead, so it stays inside the attempt budget
        // and the log names something a maintainer can act on.
        None if legacy_codeg_policy().is_match(&content) => {
            tracing::error!(target: "codeg_lib::acp::cursor_acp_retry_compat", 
                "Cursor ACP retry compatibility patch: bundle carries codeg's earlier \
                 wrong-local splice but no repair could be planned \
                 (version={}, bundle={})",
                normalized,
                bundle_path.display()
            );
            log_status(
                CompatPatchStatus::PatternMismatch,
                &normalized,
                Some(&bundle_path),
            );
            return CompatPatchStatus::PatternMismatch;
        }
        None => match own_splice_options_local(&content) {
            Some(options_local) => (
                Cow::Borrowed(content.as_str()),
                Some(options_local),
                CompatPatchStatus::AlreadyFixed,
            ),
            None => {
                let status = if content.contains(ENABLE_AGENT_RETRIES_MARKER) {
                    CompatPatchStatus::AlreadyFixed
                } else {
                    CompatPatchStatus::PatternMismatch
                };
                log_status(status, &normalized, Some(&bundle_path));
                return status;
            }
        },
    };

    // Then the closure the completion drain reuses, wherever the options splice
    // is ours. A closure that cannot be vouched for keeps the options' answer
    // for every action it runs, which is how every build behaved before the
    // drain began running for codeg; it is logged, not refused, so a user
    // message still gets its retries.
    let follow_up = match options_local.as_deref() {
        Some(options_local) => plan_follow_up(&base, options_local),
        None if run_closure().is_match(&base) => FollowUpPlan::Unrecognised,
        None => FollowUpPlan::Absent,
    };
    let (patched, status) = match follow_up {
        FollowUpPlan::Insert { at, text } => {
            let mut patched = String::with_capacity(base.len() + text.len());
            patched.push_str(&base[..at]);
            patched.push_str(&text);
            patched.push_str(&base[at..]);
            let status = match status {
                CompatPatchStatus::AlreadyFixed => CompatPatchStatus::Applied,
                status => status,
            };
            (Cow::Owned(patched), status)
        }
        FollowUpPlan::Unrecognised => {
            tracing::warn!(target: "codeg_lib::acp::cursor_acp_retry_compat", 
                "Cursor ACP retry compatibility patch: the run closure the completion \
                 drain reuses was not recognised, so follow-up actions keep the user \
                 message's retry policy (version={}, bundle={})",
                normalized,
                bundle_path.display()
            );
            (base, status)
        }
        FollowUpPlan::Absent | FollowUpPlan::Present => (base, status),
    };
    if status == CompatPatchStatus::AlreadyFixed {
        log_status(status, &normalized, Some(&bundle_path));
        return status;
    }

    if let Err(err) = write_atomically(&bundle_path, &patched) {
        tracing::warn!(target: "codeg_lib::acp::cursor_acp_retry_compat", 
            "Cursor ACP retry compatibility patch: write failed (version={}, bundle={}, err={})",
            normalized,
            bundle_path.display(),
            err
        );
        log_status(
            CompatPatchStatus::PatternMismatch,
            &normalized,
            Some(&bundle_path),
        );
        return CompatPatchStatus::PatternMismatch;
    }

    log_status(status, &normalized, Some(&bundle_path));
    status
}

/// How many times the same install may answer `PatternMismatch` before that is
/// taken as settled.
///
/// The successful outcomes are stable by construction and memoized on the
/// first pass, but `PatternMismatch` is also where every transient failure
/// lands — a read that lost a race with an antivirus scan, a `rename` the
/// filesystem refused. Memoizing the first of those would suppress the patch
/// for the rest of the process; retrying it forever would put the ~9 MB scan
/// back on a hot path. A few attempts is both.
const MAX_MISMATCH_ATTEMPTS: u32 = 3;

/// Outcomes already reached for a managed install in this process, with the
/// number of attempts behind each.
///
/// Resolving the bundle means reading every `*.index.js` chunk in
/// `dist-package` until the ACP one turns up (~9 MB across ~70 files for
/// Cursor), and the cache-hit hook runs on every connect, preflight and
/// diagnostics call — so without this the same megabytes are re-read, with
/// blocking I/O on an async worker, for the lifetime of the app. Locking it
/// also serializes patch attempts, so two callers never write the same bundle
/// at once.
fn attempted() -> &'static Mutex<HashMap<PathBuf, (CompatPatchStatus, u32)>> {
    static ATTEMPTED: OnceLock<Mutex<HashMap<PathBuf, (CompatPatchStatus, u32)>>> = OnceLock::new();
    ATTEMPTED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Patch a managed install that is being REUSED from the cache. At most one
/// bundle scan per install per process — see [`attempted`].
pub fn maybe_apply_for_agent(
    agent_id: &str,
    platform_dir: &Path,
    version: &str,
) -> CompatPatchStatus {
    apply_for_agent(agent_id, platform_dir, version, false)
}

/// Patch a managed install that was just downloaded and extracted.
///
/// Bypasses (and refreshes) the memo: a fresh extraction replaces the very
/// bytes an earlier outcome described, so a re-install after `clear_agent_cache`
/// must not inherit the previous install's "already handled".
pub fn apply_after_install_for_agent(
    agent_id: &str,
    platform_dir: &Path,
    version: &str,
) -> CompatPatchStatus {
    apply_for_agent(agent_id, platform_dir, version, true)
}

fn apply_for_agent(
    agent_id: &str,
    platform_dir: &Path,
    version: &str,
    force: bool,
) -> CompatPatchStatus {
    if agent_id != CURSOR_AGENT_ID {
        return CompatPatchStatus::NotApplicable;
    }
    // Held across the patch so a concurrent caller waits for the outcome
    // rather than racing it onto the same file.
    let Ok(mut attempted) = attempted().lock() else {
        // A poisoned lock means a previous attempt panicked mid-patch; do not
        // touch the bundle again on the strength of that.
        return CompatPatchStatus::PatternMismatch;
    };
    let previous = attempted.get(platform_dir).copied();
    if !force {
        if let Some((status, attempts)) = previous {
            if status.is_success() || attempts >= MAX_MISMATCH_ATTEMPTS {
                return status;
            }
        }
    }
    let status = maybe_apply(platform_dir, version);
    if status != CompatPatchStatus::NotApplicable {
        // A fresh install starts its own attempt budget: the bytes the earlier
        // mismatches were counted against are gone.
        let attempts = if force {
            1
        } else {
            previous.map_or(1, |(_, attempts)| attempts + 1)
        };
        attempted.insert(platform_dir.to_path_buf(), (status, attempts));
    }
    status
}

fn find_agent_session_bundle(dist_package: &Path) -> Option<PathBuf> {
    let mut chunks: Vec<PathBuf> = std::fs::read_dir(dist_package)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".index.js"))
                && path.is_file()
        })
        .collect();
    // `read_dir` yields in filesystem order, so sort: which chunk we inspect
    // first — and therefore what a malformed sibling can perturb — should not
    // depend on the machine.
    chunks.sort();

    for path in chunks {
        // A chunk we cannot read, or that is not UTF-8, is simply not ours.
        // Returning here instead would abandon the search for the ACP chunk
        // because of an unrelated file and leave the bundle unpatched.
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if content.contains(AGENT_SESSION_MODULE) {
            return Some(path);
        }
    }
    None
}

fn write_atomically(path: &Path, content: &str) -> Result<(), AcpError> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .ok_or_else(|| AcpError::DownloadFailed("bundle path has no parent".into()))?;
    // Per-writer name: a fixed one lets a second writer truncate the staging
    // file another is still filling, and the first `rename` then publishes a
    // half-written bundle over Cursor's chunk.
    let tmp = parent.join(format!(
        ".codeg-acp-retry-patch-{}-{}.tmp",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = std::fs::write(&tmp, content.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(AcpError::DownloadFailed(format!(
            "write temp bundle patch: {e}"
        )));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        // Never leave staging bytes inside the agent's own package dir.
        let _ = std::fs::remove_file(&tmp);
        return Err(AcpError::DownloadFailed(format!(
            "commit bundle patch: {e}"
        )));
    }
    Ok(())
}

fn normalize_version_label(version: &str) -> String {
    let trimmed = version.trim();
    if let Some(stripped) = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
    {
        stripped.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn log_status(status: CompatPatchStatus, version: &str, bundle: Option<&Path>) {
    match bundle {
        Some(path) => tracing::info!(target: "codeg_lib::acp::cursor_acp_retry_compat", 
            "Cursor ACP retry compatibility patch: {} (version={}, bundle={})",
            status.log_label(),
            version,
            path.display()
        ),
        None => tracing::info!(target: "codeg_lib::acp::cursor_acp_retry_compat", 
            "Cursor ACP retry compatibility patch: {} (version={})",
            status.log_label(),
            version
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_VERSION: &str = TRIAGED_AFFECTED_VERSIONS[0];

    /// The run-options statement exactly as `2026.09.15-d2fe57e` ships it on
    /// **darwin/arm64**, from `dist-package/2698.index.js`. Byte-identical in
    /// `2026.09.18-9a7762b` (`dist-package/1006.index.js`) and in both darwin
    /// archives of `2026.09.26-dd393fe` (`5672.index.js` arm64, `9841` x64).
    const REAL_DARWIN_RUN_OPTIONS: &str = concat!(
        r#"y=new c.ConversationAction({action:{case:"userMessageAction",value:d}}),"#,
        r#"M=Object.assign(Object.assign({conversationId:this.agentStore.getId(),"#,
        r#"headers:(0,T.o)(this.agentStore),requestedModel:b.requestedModel},"#,
        r#"(0,S.U)({modelManager:this.sharedServices.modelManager,"#,
        r#"configProvider:this.sharedServices.configProvider,"#,
        r#"parentMaxMode:null==g?void 0:g.maxMode})),"#,
        r#"{onConnectionStateChange:e=>{"reconnecting"===e.state?"#,
        r#"(0,w.debugLog)("Connection state: reconnecting"):"connected"===e.state&&"#,
        r#"(0,w.debugLog)("Connection state: connected")},onErrorNotRetried:e=>{"#,
        r#"(0,I.Z)({configProvider:this.sharedServices.configProvider,info:e})}})"#,
    );

    /// The same statement from the same release's **linux/x64** archive
    /// (`dist-package/1699.index.js`). Byte-identical to the darwin one except
    /// that `y` and `b` are swapped — `y` is the model request here, and the
    /// `ConversationAction` is `b`. This pair is the whole reason the splice is
    /// derived; see the module docs. Byte-identical in `2026.09.18-9a7762b`
    /// (same chunk number).
    const REAL_LINUX_RUN_OPTIONS: &str = concat!(
        r#"b=new c.ConversationAction({action:{case:"userMessageAction",value:d}}),"#,
        r#"k=Object.assign(Object.assign({conversationId:this.agentStore.getId(),"#,
        r#"headers:(0,T.o)(this.agentStore),requestedModel:y.requestedModel},"#,
        r#"(0,S.U)({modelManager:this.sharedServices.modelManager,"#,
        r#"configProvider:this.sharedServices.configProvider,"#,
        r#"parentMaxMode:null==g?void 0:g.maxMode})),"#,
        r#"{onConnectionStateChange:e=>{"reconnecting"===e.state?"#,
        r#"(0,w.debugLog)("Connection state: reconnecting"):"connected"===e.state&&"#,
        r#"(0,w.debugLog)("Connection state: connected")},onErrorNotRetried:e=>{"#,
        r#"(0,I.Z)({configProvider:this.sharedServices.configProvider,info:e})}})"#,
    );

    /// `2026.09.18-9a7762b`'s **windows/x64** archive
    /// (`dist-package/5072.index.js`), which is neither of the above: it takes
    /// the action local from darwin (`y`) and the object-assign local from
    /// linux (`k`). Proof that the two locals vary independently, so "the
    /// darwin one" and "the linux one" are not two variants to choose between.
    /// `2026.09.26-dd393fe` ships exactly this statement in all four of its
    /// linux and windows archives.
    const REAL_WINDOWS_RUN_OPTIONS: &str = concat!(
        r#"y=new c.ConversationAction({action:{case:"userMessageAction",value:d}}),"#,
        r#"k=Object.assign(Object.assign({conversationId:this.agentStore.getId(),"#,
        r#"headers:(0,T.o)(this.agentStore),requestedModel:b.requestedModel},"#,
        r#"(0,S.U)({modelManager:this.sharedServices.modelManager,"#,
        r#"configProvider:this.sharedServices.configProvider,"#,
        r#"parentMaxMode:null==g?void 0:g.maxMode})),"#,
        r#"{onConnectionStateChange:e=>{"reconnecting"===e.state?"#,
        r#"(0,w.debugLog)("Connection state: reconnecting"):"connected"===e.state&&"#,
        r#"(0,w.debugLog)("Connection state: connected")},onErrorNotRetried:e=>{"#,
        r#"(0,I.Z)({configProvider:this.sharedServices.configProvider,info:e})}})"#,
    );

    /// The earlier generation (`2026.09.02-c22c1a3` / `2026.09.10-fd3934a`),
    /// which binds the debug-log module to `S`, `onErrorNotRetried` to `P` and
    /// the action to `I`. One anchor has to cover this too.
    const OLD_GENERATION_RUN_OPTIONS: &str = concat!(
        r#"I=new c.ConversationAction({action:{case:"userMessageAction",value:d}}),"#,
        r#"M=Object.assign(Object.assign({conversationId:this.agentStore.getId()},"#,
        r#"(0,S.U)({modelManager:this.sharedServices.modelManager})),"#,
        r#"{onConnectionStateChange:e=>{"reconnecting"===e.state?"#,
        r#"(0,S.debugLog)("Connection state: reconnecting"):"connected"===e.state&&"#,
        r#"(0,S.debugLog)("Connection state: connected")},onErrorNotRetried:e=>{"#,
        r#"(0,P.Z)({configProvider:this.sharedServices.configProvider,info:e})}})"#,
    );

    /// The run-options statement exactly as `2026.09.28-64d2043` ships it in
    /// all six of its archives (`dist-package/3115.index.js` darwin/arm64,
    /// `9824` darwin/x64, `6136` both linux, `4360` windows/arm64, `8210`
    /// windows/x64): the first ES2020 build. One object literal with a spread
    /// replaces the `Object.assign` chain, and the debug-log export is
    /// minified (`I.cY`). `2026.10.01-14929f9` ships the same bytes in all six
    /// of its archives (`3990` darwin/arm64, `6787` darwin/x64, `6136` both
    /// linux, `8971` windows/arm64, `9389` windows/x64), and so do both
    /// `2026.10.14` builds: `0f9edde` (`4909` darwin/arm64, `2397` darwin/x64,
    /// `6136` both linux, `2669` windows/arm64, `6995` windows/x64) and
    /// `941492e` (`3482` darwin/arm64, `1437` darwin/x64, `6136` both linux,
    /// `2280` windows/arm64, `6738` windows/x64), as does `2026.10.16-e3cb207`
    /// (`5300` darwin/arm64, `6460` darwin/x64, `6136` both linux, `4063`
    /// windows/arm64, `6489` windows/x64), and so do `2026.10.18-ea085cb`
    /// (`4791` darwin/arm64, `3059` darwin/x64, `6136` both linux, `8014`
    /// windows/arm64, `4188` windows/x64) and `2026.10.19-6bbf2c4` (`9152`
    /// darwin/arm64, `7534` darwin/x64, `6136` both linux, `5266`
    /// windows/arm64, `9544` windows/x64). `2026.10.22-27dcf5f` (`7096`
    /// darwin/arm64, `8868` darwin/x64, `6136` both linux, `5389`
    /// windows/arm64, `3635` windows/x64) ships it with the headers module
    /// named `M` instead of `P`, and on darwin/x64 the spread helper's module
    /// is `y` and `onErrorNotRetried`'s is `S`, the reverse of this fixture.
    /// `2026.11.05-86047df` (`9673` darwin/arm64, `8403` darwin/x64, `6136`
    /// both linux, `3327` windows/arm64, `697` windows/x64) ships 27dcf5f's
    /// darwin/arm64 statement byte for byte in all six archives, and
    /// `2026.11.11-b912975` (`4119` darwin/arm64, `8056` darwin/x64, `6136`
    /// both linux, `8372` windows/arm64, `7590` windows/x64) ships it with the
    /// headers module named `T`, and `2026.11.13-eacade1` (`8104`
    /// darwin/arm64, `9326` darwin/x64, `178` both linux, `4410`
    /// windows/arm64, `3458` windows/x64) ships b912975's statement in five
    /// archives and names the headers module `M` on darwin/x64.
    /// `2026.11.22-e9042b2` (`206` darwin/arm64, `3222` darwin/x64, `178`
    /// both linux, `1182` windows/arm64, `8082` windows/x64) ships one
    /// statement byte for byte in all six archives, with the headers module
    /// `T` and the other locals renamed (the options local is `v`).
    /// `2026.11.30-6facbbb` (`4760` darwin/arm64, `7598` darwin/x64, `178`
    /// both linux, `718` windows/arm64, `2050` windows/x64) ships e9042b2's
    /// statement byte for byte in all six archives.
    /// `2026.12.02-5c6ebdc` (`7206` darwin/arm64, `1216` darwin/x64, `178`
    /// both linux, `6110` windows/arm64, `9374` windows/x64) ships 6facbbb's
    /// statement in all six archives with the headers module named `M` and
    /// the spread helper's module `T`.
    /// `2026.12.04-3564be9` (`4650` darwin/arm64, `4725` darwin/x64, `6136`
    /// both linux, `4716` windows/arm64, `6910` windows/x64) ships 5c6ebdc's
    /// statement with the headers module named `P` in five archives; on
    /// darwin/x64 it is still `M` and the spread helper's module is `P`.
    /// `2026.12.10-bbb5732` (`5160` darwin/arm64, `2696` darwin/x64, `6136`
    /// both linux, `7068` windows/arm64, `9694` windows/x64) renames every
    /// local it binds or reads (the action `v`, the options `C`, or `w` on
    /// windows; the headers module `k`, the debug log's `S`,
    /// `onErrorNotRetried`'s `M`) and is otherwise 3564be9's statement.
    /// `2026.12.14-b001b4d` (`1888` darwin/arm64, `2496` darwin/x64, `6136`
    /// both linux, `4219` windows/arm64, `7645` windows/x64) ships one
    /// statement byte for byte in all six archives, renaming bbb5732's locals
    /// again: the action `f`, the options `v` (windows included), the model
    /// request `g`, the spread helper's module `P`, the debug log's `y` and
    /// `onErrorNotRetried`'s `S`; the headers module is still `k`.
    /// `2026.12.15-99da7c2` (`6661` darwin/arm64, `6178` darwin/x64, `6136`
    /// both linux, `554` windows/arm64, `8880` windows/x64) ships b001b4d's
    /// statement with the debug log's module named `I` in all six archives;
    /// on darwin/x64 the spread helper's module is `T`.
    const REAL_ES2020_RUN_OPTIONS: &str = concat!(
        r#"f=new d.ConversationAction({action:{case:"userMessageAction",value:l}}),"#,
        r#"w={conversationId:this.agentStore.getId(),headers:(0,P.o)(this.agentStore),"#,
        r#"requestedModel:m.requestedModel,...(0,S.U)({modelManager:this.sharedServices.modelManager,"#,
        r#"configProvider:this.sharedServices.configProvider,parentMaxMode:h?.maxMode}),"#,
        r#"onConnectionStateChange:e=>{"reconnecting"===e.state?"#,
        r#"(0,I.cY)("Connection state: reconnecting"):"connected"===e.state&&"#,
        r#"(0,I.cY)("Connection state: connected")},onErrorNotRetried:e=>{"#,
        r#"(0,y.Z)({configProvider:this.sharedServices.configProvider,info:e})}}"#,
    );

    /// The statement as `2026.12.23-045d656` ships it on darwin/arm64
    /// (`dist-package/3978.index.js`), the first build out of another minifier.
    /// Both linux archives (`6136`) ship the same bytes, and both windows ones
    /// (`5337` arm64, `8183` x64) name the requested model `we` instead of
    /// `Se` and `onErrorNotRetried`'s module `w` instead of `S`.
    const REAL_2026_12_23_RUN_OPTIONS: &str = concat!(
        r#"Ae=new y.ConversationAction({action:{case:"userMessageAction",value:fe}}),"#,
        r#"Re={conversationId:this.agentStore.getId(),headers:(0,x.o)(this.agentStore),"#,
        r#"requestedModel:Pe.requestedModel,...(0,v.U)({modelManager:this.sharedServices.modelManager,"#,
        r#"configProvider:this.sharedServices.configProvider,parentMaxMode:Se?.maxMode}),"#,
        r#"onConnectionStateChange:he=>{he.state==="reconnecting"?"#,
        r#"(0,t.cY)("Connection state: reconnecting"):he.state==="connected"&&"#,
        r#"(0,t.cY)("Connection state: connected")},onErrorNotRetried:he=>{"#,
        r#"(0,S.Z)({configProvider:this.sharedServices.configProvider,info:he})}}"#,
    );

    /// The same build's **darwin/x64** archive (`dist-package/5817.index.js`):
    /// `Ae` is the model request here, and the action is `Pe`.
    const REAL_2026_12_23_DARWIN_X64_RUN_OPTIONS: &str = concat!(
        r#"Pe=new y.ConversationAction({action:{case:"userMessageAction",value:fe}}),"#,
        r#"Re={conversationId:this.agentStore.getId(),headers:(0,x.o)(this.agentStore),"#,
        r#"requestedModel:Ae.requestedModel,...(0,v.U)({modelManager:this.sharedServices.modelManager,"#,
        r#"configProvider:this.sharedServices.configProvider,parentMaxMode:Se?.maxMode}),"#,
        r#"onConnectionStateChange:he=>{he.state==="reconnecting"?"#,
        r#"(0,t.cY)("Connection state: reconnecting"):he.state==="connected"&&"#,
        r#"(0,t.cY)("Connection state: connected")},onErrorNotRetried:he=>{"#,
        r#"(0,S.Z)({configProvider:this.sharedServices.configProvider,info:he})}}"#,
    );

    /// What follows [`REAL_2026_12_23_RUN_OPTIONS`] up to the first run. The
    /// linux archives ship the same bytes, windows names the requested model
    /// `we`, and darwin/x64 names the tools `Ne` and the context `P`.
    const REAL_2026_12_23_RUN_CLOSURE: &str = concat!(
        r#";(0,j.sx)("cli.request.create",{length:J.length,model:Se?.modelId??"#,
        r#"this.currentModel.modelId??"unknown",mode:_,conversationId:this.agentStore.getId()});"#,
        r#"const ke=await this.mcpLease.getTools(A);"#,
        r#"Ce=he=>this.sharedServices.agentClient.run(A,this.agentStore.getConversationStateStructure(),"#,
        r#"he,Pe.modelDetails,ye,this.resources,this.agentStore.getBlobStore(),ce,this.agentStore,ke,Re),"#,
        r#"await Ce(Ae)"#,
    );

    /// The statement as `2026.12.29-c9d2c23` ships it on darwin/arm64
    /// (`dist-package/6349.index.js`), whose options are named `$e`.
    /// darwin/x64 (`7822`) and both linux archives (`6136`) ship the same
    /// bytes, and both windows ones (`2774` arm64, `9716` x64) name
    /// `onErrorNotRetried`'s module `S` instead of `w`.
    const REAL_2026_12_29_RUN_OPTIONS: &str = concat!(
        r#"xe=new y.ConversationAction({action:{case:"userMessageAction",value:ue}}),"#,
        r#"$e={conversationId:this.agentStore.getId(),headers:(0,x.o)(this.agentStore),"#,
        r#"requestedModel:Me.requestedModel,...(0,C.U)({modelManager:this.sharedServices.modelManager,"#,
        r#"configProvider:this.sharedServices.configProvider,parentMaxMode:ve?.maxMode}),"#,
        r#"onConnectionStateChange:me=>{me.state==="reconnecting"?"#,
        r#"(0,t.cY)("Connection state: reconnecting"):me.state==="connected"&&"#,
        r#"(0,t.cY)("Connection state: connected")},onErrorNotRetried:me=>{"#,
        r#"(0,w.Z)({configProvider:this.sharedServices.configProvider,info:me})}}"#,
    );

    /// What follows [`REAL_2026_12_29_RUN_OPTIONS`] up to the first run. The
    /// linux archives name the tools `Ne`, and windows also the closure `Se`.
    const REAL_2026_12_29_RUN_CLOSURE: &str = concat!(
        r#";(0,V.sx)("cli.request.create",{length:H.length,model:ve?.modelId??"#,
        r#"this.currentModel.modelId??"unknown",mode:D,conversationId:this.agentStore.getId()});"#,
        r#"const ke=await this.mcpLease.getTools(A);"#,
        r#"we=me=>this.sharedServices.agentClient.run(A,this.agentStore.getConversationStateStructure(),"#,
        r#"me,Me.modelDetails,ye,this.resources,this.agentStore.getBlobStore(),he,this.agentStore,ke,$e),"#,
        r#"await we(xe)"#,
    );

    /// What follows [`REAL_ES2020_RUN_OPTIONS`] up to the first run, exactly as
    /// `2026.10.01-14929f9` and both `2026.10.14` builds ship it on darwin/arm64:
    /// the closure every action of the prompt is run through, which the
    /// completion drain reuses for its follow-ups. The other archives name the
    /// closure `F`, and windows names the tools local `M`. `2026.10.16-e3cb207`
    /// names it `F` on darwin/arm64 too and is otherwise identical.
    /// `2026.10.18-ea085cb` ships it byte for byte on darwin/x64, and the other
    /// archives differ the same way as before. `2026.10.19-6bbf2c4` names it
    /// `F` in all six archives and is otherwise identical, windows still naming
    /// the tools local `M`. `2026.10.22-27dcf5f` names it `q` and the tools
    /// local `P` in all six archives, and is otherwise identical, as are
    /// `2026.11.05-86047df` and `2026.11.11-b912975`. `2026.11.13-eacade1`
    /// names it `U` on darwin/arm64 and `F` in the other five, darwin/x64
    /// passes its tools as `T`, and it is otherwise identical.
    /// `2026.11.22-e9042b2` names it `O` in all six archives, passes its tools
    /// as `I`, and is otherwise identical. `2026.11.30-6facbbb` names it `O`
    /// in all six archives too, passes its tools as `I` on darwin and windows
    /// and as `b` on both linux, and is otherwise identical.
    /// `2026.12.02-5c6ebdc` ships 6facbbb's closure byte for byte in all six
    /// archives.
    /// `2026.12.04-3564be9` names it `O` and passes its tools as `I` in all
    /// six archives, both linux included, and is otherwise identical.
    /// `2026.12.10-bbb5732` names it `_` in all six archives, passes its
    /// tools as `I` and its options as `C` (`w` on windows), and is
    /// otherwise identical.
    /// `2026.12.14-b001b4d` names it `_` in all six archives, passes its
    /// tools as `I` and its options as `v` (windows included), and is
    /// otherwise identical.
    /// `2026.12.15-99da7c2` names it `_` in all six archives, passes its
    /// tools as `y` and its options as `v`, and is otherwise identical.
    const REAL_ES2020_RUN_CLOSURE: &str = concat!(
        r#";(0,v.sx)("cli.request.create",{length:n.length,model:h?.modelId??"#,
        r#"this.currentModel.modelId??"unknown",mode:a,conversationId:this.agentStore.getId()});"#,
        r#"const k=await this.mcpLease.getTools(t);"#,
        r#"E=e=>this.sharedServices.agentClient.run(t,this.agentStore.getConversationStateStructure(),"#,
        r#"e,m.modelDetails,R,this.resources,this.agentStore.getBlobStore(),c,this.agentStore,k,w),"#,
        r#"await E(f)"#,
    );

    fn chunk(run_options: &str) -> String {
        format!("exports.modules={{{AGENT_SESSION_MODULE}(e,t,o){{placeholder {run_options} end}}}}")
    }

    fn chunk_with_closure(run_options: &str) -> String {
        chunk(&format!("{run_options}{REAL_ES2020_RUN_CLOSURE}"))
    }

    fn write_bundle(dir: &Path, content: &str) -> PathBuf {
        let dist = dir.join("dist-package");
        std::fs::create_dir_all(&dist).unwrap();
        let path = dist.join("2471.index.js");
        std::fs::write(&path, content).unwrap();
        path
    }

    fn patched_bundle(dir: &Path) -> String {
        let bundle = find_agent_session_bundle(&dir.join("dist-package")).unwrap();
        std::fs::read_to_string(bundle).unwrap()
    }

    #[test]
    fn unknown_version_is_not_applicable() {
        let tmp = tempfile::tempdir().unwrap();
        let status = maybe_apply(tmp.path(), "2026.08.11-e8db854");
        assert_eq!(status, CompatPatchStatus::NotApplicable);
    }

    #[test]
    fn affected_version_without_bundle_is_pattern_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let status = maybe_apply(tmp.path(), SAMPLE_VERSION);
        assert_eq!(status, CompatPatchStatus::PatternMismatch);
    }

    // THE REGRESSION. Both archives of `2026.09.15-d2fe57e` carry the same
    // run-options bytes, and the previous patch — which remembered the darwin
    // local — spliced `y.action.case` into the Linux bundle, where `y` is
    // `{modelDetails,requestedModel}`. Every turn then died with
    // `TypeError: Cannot read properties of undefined (reading 'case')` before
    // the request left the process. The local has to come from the bundle.
    #[test]
    fn each_platform_archive_gets_its_own_action_local() {
        for (label, run_options, expected_local, open) in [
            ("darwin", REAL_DARWIN_RUN_OPTIONS, "y", ")),{"),
            ("linux", REAL_LINUX_RUN_OPTIONS, "b", ")),{"),
            ("windows", REAL_WINDOWS_RUN_OPTIONS, "y", ")),{"),
            ("old-generation", OLD_GENERATION_RUN_OPTIONS, "I", ")),{"),
            ("es2020", REAL_ES2020_RUN_OPTIONS, "f", "}),"),
            ("2026.12.23", REAL_2026_12_23_RUN_OPTIONS, "Ae", "}),"),
            (
                "2026.12.23 darwin/x64",
                REAL_2026_12_23_DARWIN_X64_RUN_OPTIONS,
                "Pe",
                "}),",
            ),
            ("2026.12.29", REAL_2026_12_29_RUN_OPTIONS, "xe", "}),"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_bundle(tmp.path(), &chunk(run_options));
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::Applied,
                "{label} archive did not patch"
            );
            let patched = patched_bundle(tmp.path());
            let policy = retry_policy_expression(expected_local);
            assert!(
                patched.contains(&format!("{open}{policy}onConnectionStateChange:")),
                "{label} archive: the policy reads the wrong local or sits elsewhere"
            );
            // Nothing is rewritten — the policy is only inserted.
            assert_eq!(
                patched.replacen(&policy, "", 1),
                chunk(run_options),
                "{label} archive: bytes other than the policy changed"
            );
        }
    }

    // The injected expression must be unable to throw even if the local it
    // names turns out to be the wrong object — that is the second, independent
    // guard against the failure above.
    #[test]
    fn the_policy_short_circuits_before_dereferencing_the_action() {
        let policy = retry_policy_expression("y");
        assert!(
            policy.starts_with("enableAgentRetries:!(y&&y.action)||"),
            "policy must test the action before reading it: {policy}"
        );
        assert!(policy.ends_with("\"goalContinuationAction\"!==y.action.case,"));
        // Upstream's three cases, all read off the same local.
        for case in [
            "shellCommandAction",
            "backgroundTaskCompletionAction",
            "goalContinuationAction",
        ] {
            assert!(policy.contains(&format!("\"{case}\"!==y.action.case")), "{case}");
        }
    }

    // Installs that already took the bad splice answer the marker check with
    // "already fixed", so the repair has to recognise codeg's own handiwork and
    // rewrite it against the local the bundle actually declares. Without this
    // every Linux install stays broken until its agent cache is cleared.
    #[test]
    fn a_wrong_local_from_the_previous_patch_is_repaired_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        // Exactly what the old table wrote into the Linux bundle.
        let broken = REAL_LINUX_RUN_OPTIONS.replace(
            "})),{onConnectionStateChange",
            "})),{enableAgentRetries:\"shellCommandAction\"!==y.action.case\
             &&\"backgroundTaskCompletionAction\"!==y.action.case\
             &&\"goalContinuationAction\"!==y.action.case,onConnectionStateChange",
        );
        assert!(broken.contains("enableAgentRetries:"), "fixture must be spliced");
        write_bundle(tmp.path(), &chunk(&broken));

        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Repaired
        );
        let patched = patched_bundle(tmp.path());
        assert!(patched.contains(&retry_policy_expression("b")));
        assert!(
            !patched.contains("\"shellCommandAction\"!==y.action.case"),
            "the wrong local must be gone, not merely joined"
        );
        assert_eq!(patched.matches(ENABLE_AGENT_RETRIES_MARKER).count(), 1);

        // And the repair settles: a second pass has nothing left to do.
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::AlreadyFixed
        );
    }

    #[test]
    fn second_application_is_already_fixed() {
        for run_options in [
            REAL_DARWIN_RUN_OPTIONS,
            REAL_ES2020_RUN_OPTIONS,
            REAL_2026_12_23_RUN_OPTIONS,
            REAL_2026_12_29_RUN_OPTIONS,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_bundle(tmp.path(), &chunk(run_options));
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::Applied
            );
            let once = patched_bundle(tmp.path());
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::AlreadyFixed
            );
            assert_eq!(
                patched_bundle(tmp.path()),
                once,
                "a second pass wrote again"
            );
        }
    }

    #[test]
    fn upstream_fixed_bundle_is_already_fixed() {
        for (run_options, head, upstream) in [
            (
                REAL_DARWIN_RUN_OPTIONS,
                "})),{onConnectionStateChange",
                "})),{enableAgentRetries:(0,w5.w5)(y.action.case),onConnectionStateChange",
            ),
            (
                REAL_ES2020_RUN_OPTIONS,
                "}),onConnectionStateChange",
                "}),enableAgentRetries:(0,v.w5)(f.action.case),onConnectionStateChange",
            ),
            (
                REAL_2026_12_23_RUN_OPTIONS,
                "}),onConnectionStateChange",
                "}),enableAgentRetries:(0,F.w5)(Ae.action.case),onConnectionStateChange",
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let content = chunk(&run_options.replace(head, upstream));
            write_bundle(tmp.path(), &content);
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::AlreadyFixed
            );
            assert_eq!(
                patched_bundle(tmp.path()),
                content,
                "upstream's own flag must be left alone"
            );
        }
    }

    #[test]
    fn unexpected_bundle_structure_is_pattern_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        write_bundle(
            tmp.path(),
            &format!("exports.modules={{{AGENT_SESSION_MODULE}(){{broken"),
        );
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::PatternMismatch
        );
    }

    // Deriving the local only answers anything if there is exactly one
    // candidate. Two `agentClient.run` call sites, or two run-options tails,
    // and "the one before the anchor" stops being a fact — leave the bundle
    // alone rather than pick.
    #[test]
    fn an_ambiguous_bundle_is_not_patched() {
        // The ES2017 statement minus its action declarator: just the options.
        let es2017_options = REAL_DARWIN_RUN_OPTIONS.split_once("}}),").unwrap().1;
        for run_options in [
            format!("{REAL_DARWIN_RUN_OPTIONS};{REAL_DARWIN_RUN_OPTIONS}"),
            format!(
                "x=new c.ConversationAction({{action:{{case:\"userMessageAction\",value:d}}}});\
                 {REAL_DARWIN_RUN_OPTIONS}"
            ),
            // One tail of each output is still two tails.
            format!("{REAL_ES2020_RUN_OPTIONS};{es2017_options}"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_bundle(tmp.path(), &chunk(&run_options));
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::PatternMismatch
            );
        }
    }

    // The declarator has to be reachable from the insertion point, in the same
    // statement list. A `ConversationAction` built inside some other function
    // would be a name that is not in scope where the policy lands.
    #[test]
    fn a_declaration_from_another_scope_does_not_qualify() {
        for (run_options, declarator, nested) in [
            (
                REAL_DARWIN_RUN_OPTIONS,
                "y=new c.ConversationAction({action:{case:\"userMessageAction\",value:d}}),",
                "q=()=>{const y=new c.ConversationAction({action:{case:\"userMessageAction\",value:d}})},",
            ),
            (
                REAL_ES2020_RUN_OPTIONS,
                "f=new d.ConversationAction({action:{case:\"userMessageAction\",value:l}}),",
                "q=()=>{const f=new d.ConversationAction({action:{case:\"userMessageAction\",value:l}})},",
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            assert!(run_options.contains(declarator));
            write_bundle(tmp.path(), &chunk(&run_options.replace(declarator, nested)));
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::PatternMismatch
            );
        }
    }

    // The two connection-state calls are one debug-log callee in every build
    // (`w.debugLog`, `I.cY`, `t.cY`). A pair that disagrees is some other statement.
    #[test]
    fn the_two_debug_log_calls_must_share_a_callee() {
        for (run_options, second, other) in [
            (
                REAL_DARWIN_RUN_OPTIONS,
                "(0,w.debugLog)(\"Connection state: connected\")",
                "(0,x.debugLog)(\"Connection state: connected\")",
            ),
            (
                REAL_ES2020_RUN_OPTIONS,
                "(0,I.cY)(\"Connection state: connected\")",
                "(0,I.cZ)(\"Connection state: connected\")",
            ),
            (
                REAL_2026_12_23_RUN_OPTIONS,
                "(0,t.cY)(\"Connection state: connected\")",
                "(0,t.cZ)(\"Connection state: connected\")",
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            assert!(run_options.contains(second));
            write_bundle(tmp.path(), &chunk(&run_options.replace(second, other)));
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::PatternMismatch
            );
        }
    }

    // The action's declarator and the run options have to come out of one
    // declarator list: with no run-options declarator between them, the
    // action local is not known to be the one these options are built for.
    #[test]
    fn the_run_options_must_be_declared_after_the_action() {
        for (run_options, declarator) in [
            (
                REAL_DARWIN_RUN_OPTIONS,
                "M=Object.assign(Object.assign({conversationId:",
            ),
            (REAL_ES2020_RUN_OPTIONS, "w={conversationId:"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            assert!(run_options.contains(declarator));
            let renamed = declarator.replace("conversationId", "requestId");
            write_bundle(
                tmp.path(),
                &chunk(&run_options.replace(declarator, &renamed)),
            );
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::PatternMismatch
            );
        }
    }

    // The pattern also fits the tail of a member-expression target. Adopting
    // `action` out of `this.action=new c.ConversationAction({…})` would name
    // something that is not a binding at all, and an undeclared identifier
    // throws before the injected `!(L&&L.action)` guard can absorb it — the one
    // misread this whole rewrite exists to rule out.
    #[test]
    fn a_member_expression_target_is_not_mistaken_for_a_binding() {
        let tmp = tempfile::tempdir().unwrap();
        let run_options = REAL_DARWIN_RUN_OPTIONS.replace(
            "y=new c.ConversationAction(",
            "this.action=new c.ConversationAction(",
        );
        write_bundle(tmp.path(), &chunk(&run_options));
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::PatternMismatch
        );
    }

    // `$` is legal in a JavaScript identifier but not in `\w`, so `$f=new …`
    // would be read as a binding named `f` — which, absent some other `f` in
    // scope, throws just the same. The name has to come back whole.
    #[test]
    fn a_dollar_binding_is_read_whole() {
        for (run_options, declarator, local) in [
            (REAL_DARWIN_RUN_OPTIONS, "y=new c.ConversationAction(", "$y"),
            (REAL_ES2020_RUN_OPTIONS, "f=new d.ConversationAction(", "$f"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            assert!(run_options.contains(declarator));
            let original = chunk(&run_options.replace(declarator, &format!("${declarator}")));
            write_bundle(tmp.path(), &original);
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::Applied
            );
            assert_eq!(
                patched_bundle(tmp.path()).replacen(&retry_policy_expression(local), "", 1),
                original
            );
        }
    }

    // A bundle still carrying the old wrong-local splice answers the
    // `enableAgentRetries:` marker check with "there is already a flag here".
    // If the repair cannot be planned, saying AlreadyFixed would log a lie AND
    // settle the memo on a bundle that crashes every prompt.
    #[test]
    fn an_unrepairable_broken_splice_is_not_reported_as_fixed() {
        let tmp = tempfile::tempdir().unwrap();
        // Legacy splice present, but the declarator was moved into a nested
        // scope, so `plan_splice` refuses.
        let broken = REAL_DARWIN_RUN_OPTIONS
            .replace(
                "y=new c.ConversationAction({action:{case:\"userMessageAction\",value:d}}),",
                "q=()=>{const y=new c.ConversationAction({action:{case:\"userMessageAction\",value:d}})},",
            )
            .replace(
                ")),{",
                &format!(
                    "{}{}",
                    ")),{",
                    concat!(
                        r#"enableAgentRetries:"shellCommandAction"!==y.action.case"#,
                        r#"&&"backgroundTaskCompletionAction"!==y.action.case"#,
                        r#"&&"goalContinuationAction"!==y.action.case,"#,
                    )
                ),
            );
        assert!(broken.contains("enableAgentRetries:"));
        write_bundle(tmp.path(), &chunk(&broken));
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::PatternMismatch
        );
    }

    // Cursor's `dist-package` holds ~70 webpack chunks. A chunk that is not
    // readable as UTF-8 (or that we simply cannot open) is not ours, and must
    // not abandon the scan for the one that is — otherwise the bundle is left
    // unpatched for a reason that has nothing to do with it.
    #[test]
    fn unreadable_sibling_chunk_does_not_abort_the_scan() {
        let tmp = tempfile::tempdir().unwrap();
        write_bundle(tmp.path(), &chunk(REAL_DARWIN_RUN_OPTIONS));
        // Sorts before the `2471.index.js` the fixture writes, so the scan
        // reaches it first on every filesystem.
        std::fs::write(
            tmp.path().join("dist-package").join("0001.index.js"),
            [0xff_u8, 0xfe, 0xfd],
        )
        .unwrap();
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied
        );
    }

    #[test]
    fn non_cursor_agent_id_is_not_applicable() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            maybe_apply_for_agent("opencode", tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::NotApplicable
        );
    }

    // The cache-hit hook runs on every connect / preflight / diagnostics call,
    // so the ~9 MB chunk scan behind it must happen at most once per install.
    // Proven by removing the tree the answer came from: a second call that
    // still answers `Applied` cannot have gone back to disk.
    #[test]
    fn cache_hit_hook_resolves_each_install_once() {
        let tmp = tempfile::tempdir().unwrap();
        write_bundle(tmp.path(), &chunk(REAL_DARWIN_RUN_OPTIONS));
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied
        );

        std::fs::remove_dir_all(tmp.path().join("dist-package")).unwrap();
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::PatternMismatch,
            "the uncached path must see the tree is gone"
        );
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied,
            "the cache-hit hook must answer from the memo, not re-read the tree"
        );
    }

    // `clear_agent_cache` + re-download reuses the same platform dir, so the
    // post-install hook has to look at the NEW bytes. Inheriting the previous
    // install's outcome would leave a freshly extracted bundle unpatched.
    #[test]
    fn post_install_hook_ignores_the_previous_installs_outcome() {
        let tmp = tempfile::tempdir().unwrap();
        write_bundle(tmp.path(), &chunk(REAL_DARWIN_RUN_OPTIONS));
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied
        );

        // Re-extraction puts an unpatched bundle back under the same path.
        write_bundle(tmp.path(), &chunk(REAL_DARWIN_RUN_OPTIONS));
        assert_eq!(
            apply_after_install_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied
        );
        assert!(patched_bundle(tmp.path()).contains(&retry_policy_expression("y")));
    }

    // Every transient failure lands on `PatternMismatch` too, so memoizing the
    // first one would let a momentary hiccup — a locked file, a refused rename
    // — leave the agent unpatched for the rest of the session.
    #[test]
    fn a_transient_mismatch_does_not_settle_the_install() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::PatternMismatch
        );

        write_bundle(tmp.path(), &chunk(REAL_DARWIN_RUN_OPTIONS));
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied,
            "a later call must still be allowed to look"
        );
    }

    // ...but an install that keeps mismatching is an install whose bytes we do
    // not recognise, and re-reading its chunks on every connect / preflight /
    // diagnostics call would be pure waste.
    #[test]
    fn a_persistent_mismatch_stops_rescanning() {
        let tmp = tempfile::tempdir().unwrap();
        for _ in 0..MAX_MISMATCH_ATTEMPTS {
            assert_eq!(
                maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::PatternMismatch
            );
        }

        write_bundle(tmp.path(), &chunk(REAL_DARWIN_RUN_OPTIONS));
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::PatternMismatch,
            "the budget is spent; the cache-hit hook stops looking"
        );
        assert_eq!(
            apply_after_install_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied,
            "a re-install still gets a fresh look"
        );
    }

    // A repaired install must settle in the memo exactly like a patched one,
    // or the ~9 MB scan comes back on every connect for the rest of the run.
    #[test]
    fn a_repair_settles_the_install_too() {
        let tmp = tempfile::tempdir().unwrap();
        let broken = REAL_LINUX_RUN_OPTIONS.replace(
            "})),{onConnectionStateChange",
            "})),{enableAgentRetries:\"shellCommandAction\"!==y.action.case\
             &&\"backgroundTaskCompletionAction\"!==y.action.case\
             &&\"goalContinuationAction\"!==y.action.case,onConnectionStateChange",
        );
        write_bundle(tmp.path(), &chunk(&broken));
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Repaired
        );
        std::fs::remove_dir_all(tmp.path().join("dist-package")).unwrap();
        assert_eq!(
            maybe_apply_for_agent(CURSOR_AGENT_ID, tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Repaired,
            "the outcome must come from the memo, not a re-read"
        );
    }

    // From 2026.10.14 the completion drain runs for watched shells on every
    // client, and it hands its follow-ups to the closure that ran the user
    // message, with the same options. The options splice answers once, for the
    // user message; the closure has to answer again for each action it runs,
    // or every follow-up inherits the user message's retries where the TUI
    // gives it none.
    #[test]
    fn the_run_closure_gets_the_policy_of_the_action_it_runs() {
        for (original, action, options, param, closure, context) in [
            (
                chunk_with_closure(REAL_ES2020_RUN_OPTIONS),
                "f",
                "w",
                "e",
                "E",
                "t",
            ),
            (
                chunk(&format!(
                    "{REAL_2026_12_23_RUN_OPTIONS}{REAL_2026_12_23_RUN_CLOSURE}"
                )),
                "Ae",
                "Re",
                "he",
                "Ce",
                "A",
            ),
            (
                chunk(&format!(
                    "{REAL_2026_12_29_RUN_OPTIONS}{REAL_2026_12_29_RUN_CLOSURE}"
                )),
                "xe",
                "$e",
                "me",
                "we",
                "A",
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            write_bundle(tmp.path(), &original);
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::Applied
            );
            let patched = patched_bundle(tmp.path());
            let options_policy = retry_policy_expression(action);
            let closure_policy = follow_up_policy_prefix(options, param);
            assert!(patched.contains(&format!("}}),{options_policy}onConnectionStateChange:")));
            assert!(
                patched.contains(&format!(
                    "{closure}={param}=>{closure_policy}\
                     this.sharedServices.agentClient.run({context},"
                )),
                "the closure must re-evaluate the policy for its own parameter"
            );
            // Two insertions; not one byte of Cursor's rewritten.
            assert_eq!(
                patched
                    .replacen(&options_policy, "", 1)
                    .replacen(&closure_policy, "", 1),
                original
            );

            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::AlreadyFixed
            );
            assert_eq!(
                patched_bundle(tmp.path()),
                patched,
                "a second pass wrote again"
            );
        }
    }

    // An install patched before the closure splice existed carries the options
    // splice alone. That flag is ours, so it must not read as upstream's fix:
    // the next pass brings the closure up to date and leaves the rest alone.
    #[test]
    fn an_install_patched_before_the_closure_splice_gets_it() {
        let tmp = tempfile::tempdir().unwrap();
        let options_only = chunk_with_closure(REAL_ES2020_RUN_OPTIONS).replacen(
            "}),onConnectionStateChange",
            &format!(
                "}}),{}onConnectionStateChange",
                retry_policy_expression("f")
            ),
            1,
        );
        assert_ne!(options_only, chunk_with_closure(REAL_ES2020_RUN_OPTIONS));
        write_bundle(tmp.path(), &options_only);
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Applied
        );
        let patched = patched_bundle(tmp.path());
        assert_eq!(
            patched.replacen(&follow_up_policy_prefix("w", "e"), "", 1),
            options_only
        );
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::AlreadyFixed
        );
    }

    // A repaired install gets the closure splice in the same write.
    #[test]
    fn a_repaired_install_gets_the_closure_splice_too() {
        let tmp = tempfile::tempdir().unwrap();
        // The ES2017 linux statement binds its options to `k`.
        let closure = ";E=e=>this.sharedServices.agentClient.run(t,\
                       this.agentStore.getConversationStateStructure(),e,m.modelDetails,k),\
                       await E(b)";
        let broken = REAL_LINUX_RUN_OPTIONS.replace(
            "})),{onConnectionStateChange",
            "})),{enableAgentRetries:\"shellCommandAction\"!==y.action.case\
             &&\"backgroundTaskCompletionAction\"!==y.action.case\
             &&\"goalContinuationAction\"!==y.action.case,onConnectionStateChange",
        );
        write_bundle(tmp.path(), &chunk(&format!("{broken}{closure}")));
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::Repaired
        );
        let patched = patched_bundle(tmp.path());
        assert!(patched.contains(&retry_policy_expression("b")));
        assert!(patched.contains(&format!(
            "E=e=>{}this.sharedServices.agentClient.run(",
            follow_up_policy_prefix("k", "e")
        )));
    }

    // The closure splice names the closure's own parameter and the options it
    // passes, so it may only land where both are what it takes them for. Any
    // other closure is left exactly as shipped, while the options splice still
    // goes in: a user message keeps its retries.
    #[test]
    fn a_closure_that_cannot_be_vouched_for_is_left_alone() {
        let head = "E=e=>this.sharedServices.agentClient.run(t,";
        let tail = "this.agentStore,k,w)";
        assert!(REAL_ES2020_RUN_CLOSURE.contains(head) && REAL_ES2020_RUN_CLOSURE.contains(tail));
        let second = REAL_ES2020_RUN_CLOSURE
            .split_once("E=e=>")
            .unwrap()
            .1
            .split_once(",await")
            .unwrap()
            .0;
        for (label, closure) in [
            (
                "runs other options",
                REAL_ES2020_RUN_CLOSURE.replace(tail, "this.agentStore,k,x)"),
            ),
            (
                "does not pass its action on",
                REAL_ES2020_RUN_CLOSURE.replace("Structure(),e,m.", "Structure(),f,m."),
            ),
            (
                // The `e` it passes on is then some outer binding, not its
                // parameter, and the prefix would name that.
                "names its parameter with a `$`",
                REAL_ES2020_RUN_CLOSURE.replace("E=e=>", "E=$e=>"),
            ),
            (
                "is the left operand of `??`",
                REAL_ES2020_RUN_CLOSURE.replace(tail, "this.agentStore,k,w)??null"),
            ),
            (
                "carries someone else's prefix",
                REAL_ES2020_RUN_CLOSURE.replace("E=e=>", "E=e=>void(w.enableAgentRetries=!0)||"),
            ),
            (
                "appears twice",
                REAL_ES2020_RUN_CLOSURE
                    .replace(",await E(f)", &format!(",G=e=>{second},await E(f)")),
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let original = chunk(&format!("{REAL_ES2020_RUN_OPTIONS}{closure}"));
            assert_ne!(
                closure, REAL_ES2020_RUN_CLOSURE,
                "{label}: fixture unchanged"
            );
            write_bundle(tmp.path(), &original);
            assert_eq!(
                maybe_apply(tmp.path(), SAMPLE_VERSION),
                CompatPatchStatus::Applied,
                "{label}: the options splice must still go in"
            );
            assert_eq!(
                patched_bundle(tmp.path()).replacen(&retry_policy_expression("f"), "", 1),
                original,
                "{label}: the closure must be left as shipped"
            );
        }
    }

    // Upstream's own flag leaves the closure alone too: the closure splice only
    // ever completes this patch's options splice, never someone else's.
    #[test]
    fn an_upstream_flag_keeps_the_closure_as_shipped() {
        let tmp = tempfile::tempdir().unwrap();
        let content = chunk_with_closure(&REAL_ES2020_RUN_OPTIONS.replace(
            "}),onConnectionStateChange",
            "}),enableAgentRetries:(0,v.w5)(f.action.case),onConnectionStateChange",
        ));
        write_bundle(tmp.path(), &content);
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::AlreadyFixed
        );
        assert_eq!(patched_bundle(tmp.path()), content);
    }

    // Like the options splice, the closure's must not be able to throw: it
    // tests the action before reading it, and it is a single expression in
    // front of the call, so the call itself is untouched.
    // A property that merely ends in this patch's splice is not it, and must
    // not be completed with the closure splice as if it were.
    #[test]
    fn a_look_alike_flag_is_not_taken_for_ours() {
        let tmp = tempfile::tempdir().unwrap();
        let content = chunk_with_closure(&REAL_ES2020_RUN_OPTIONS.replace(
            "}),onConnectionStateChange",
            &format!(
                "}}),x{}onConnectionStateChange",
                retry_policy_expression("f")
            ),
        ));
        write_bundle(tmp.path(), &content);
        assert_eq!(
            maybe_apply(tmp.path(), SAMPLE_VERSION),
            CompatPatchStatus::AlreadyFixed
        );
        assert_eq!(patched_bundle(tmp.path()), content);
    }

    #[test]
    fn the_follow_up_policy_short_circuits_before_dereferencing_the_action() {
        let prefix = follow_up_policy_prefix("w", "e");
        assert_eq!(
            prefix,
            concat!(
                r#"void(w.enableAgentRetries=!(e&&e.action)||"shellCommandAction"!==e.action.case"#,
                r#"&&"backgroundTaskCompletionAction"!==e.action.case"#,
                r#"&&"goalContinuationAction"!==e.action.case)||"#,
            )
        );
        assert!(
            prefix.starts_with("void(w.enableAgentRetries=!(e&&e.action)||"),
            "{prefix}"
        );
        assert!(
            prefix.ends_with("\"goalContinuationAction\"!==e.action.case)||"),
            "{prefix}"
        );
        for case in [
            "shellCommandAction",
            "backgroundTaskCompletionAction",
            "goalContinuationAction",
        ] {
            assert!(
                prefix.contains(&format!("\"{case}\"!==e.action.case")),
                "{case}"
            );
        }
    }

    // The patch only runs against versions somebody has opened, so it silently
    // stops doing anything the moment the registry pin moves. Fail here
    // instead: whoever bumps Cursor has to look at the new bundle and put the
    // version in one of the two lists.
    #[test]
    fn pinned_cursor_version_is_triaged() {
        let pinned = crate::acp::registry::get_agent_meta(crate::models::agent::AgentType::Cursor)
            .registry_version()
            .expect("Cursor pins a registry version");
        let pinned = normalize_version_label(pinned);
        assert!(
            TRIAGED_AFFECTED_VERSIONS.contains(&pinned.as_str())
                || UNAFFECTED_VERSIONS.contains(&pinned.as_str()),
            "cursor-agent {pinned} has not been checked for the ACP \
             `enableAgentRetries` omission. Inspect the ACP chunk \
             ({AGENT_SESSION_MODULE}) in its `dist-package`: if the \
             `agentClient.run` options still lack `enableAgentRetries`, add the \
             version to TRIAGED_AFFECTED_VERSIONS (the splice itself is derived \
             from the bundle, so there is nothing to transcribe — but do check \
             that `plan_splice` still recognises it, and that `plan_follow_up` \
             still finds the run closure the completion drain reuses); \
             otherwise add it to UNAFFECTED_VERSIONS."
        );
    }
}
