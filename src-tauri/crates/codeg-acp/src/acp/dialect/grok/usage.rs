//! Grok's live context usage: the cumulative token count each update carries,
//! over the window of the model the session runs on.

use std::path::Path;

use super::selectors::current_grok_model_id_from_opts;
use crate::acp::dialect::{RawFrame, SharedState};

/// The live usage one connection has reported.
#[derive(Debug, Default)]
pub(crate) struct GrokUsage {
    /// Context window of the model this turn runs on, resolved ONCE at turn
    /// start ([`grok_current_model_context_window`]) so the per-update usage
    /// peek never takes the state lock on the streaming hot path. `None` for a
    /// model no source states a window for — the ring then keeps falling back
    /// to the parsed per-turn stats.
    turn_window: Option<u64>,
    /// Last `(used, size)` reported as a live `UsageUpdate`. Grok repeats its
    /// cumulative `totalTokens` on nearly every update (169 of 189 in a real
    /// capture), so re-emitting each one would put a broadcast on a per-chunk
    /// hot path for a number that changes a handful of times a turn. The
    /// WINDOW is part of the key so a between-turn model switch re-emits even
    /// when the token count hasn't moved yet — otherwise the ring would keep
    /// dividing by the previous model's window.
    last: Option<(u64, u64)>,
}

impl GrokUsage {
    /// A turn starts on a model with `window`: the pair to report again when
    /// that is another denominator than the last one's
    /// ([`grok_window_change_usage`]).
    pub(crate) fn turn_started(&mut self, window: Option<u64>) -> Option<(u64, u64)> {
        self.turn_window = window;
        let moved = grok_window_change_usage(window, self.last)?;
        self.last = Some(moved);
        Some(moved)
    }

    /// The `(used, size)` a Grok update moves the context ring to, or `None`
    /// when there is nothing new to report.
    ///
    /// Grok emits no ACP `usage_update` at all; it reports a CUMULATIVE token
    /// count for the session in the OUTER `params._meta.totalTokens` of
    /// ordinary `session/update` notifications (the same number
    /// `parsers::grok::GrokTurnMeta` folds into each turn's
    /// `usage.input_tokens`). That count IS the context "used", so pairing it
    /// with the model's window fills the composer ring live — previously it
    /// only moved once a turn had been written to disk and re-parsed.
    pub(crate) fn step(&mut self, frame: &RawFrame<'_>) -> Option<(u64, u64)> {
        let step = grok_live_usage(frame, self.turn_window)?;
        if self.last == Some(step) {
            return None;
        }
        self.last = Some(step);
        Some(step)
    }
}

/// The live pair to re-emit at turn start because the DENOMINATOR moved — the
/// user switched model between turns — or `None` when nothing needs re-keying.
///
/// Two cases, and the second is why this exists at all:
///   * the new model has a window → carry the cumulative count forward onto it,
///     so the ring doesn't keep dividing by the previous model's window until
///     this turn's first token-bearing update;
///   * the new model has NO resolvable window (a BYO id that the wire, the
///     catalog and the heuristic all decline to size) → hand the denominator
///     back with `size: 0`, the frontend's own "unknown window" sentinel
///     (`rawLiveSize > 0 ? … : null`), which drops the ring to the re-parsed
///     session stats. This is what stops the previous model's window from
///     surviving indefinitely on a turn that never reports a token count.
///
/// Note `size: 0` and not `used: 0` — the frontend's `USAGE_UPDATE` reducer
/// *drops* a zero-`used` update whenever it already holds a positive one (a rule
/// that exists for Claude Code's synthetic `/context` responses), so clearing
/// via zeros would strand every attached client on the stale value while the
/// backend snapshot moved on.
pub(crate) fn grok_window_change_usage(
    window: Option<u64>,
    last: Option<(u64, u64)>,
) -> Option<(u64, u64)> {
    let (used, last_size) = last?;
    let size = window.unwrap_or(0);
    (size != last_size).then_some((used, size))
}

/// The live `(used, size)` a Grok frame carries: its cumulative
/// `_meta.totalTokens` (a zero is no reading), over `context_window`.
///
/// An unresolvable window reports `size: 0` rather than going silent — the
/// frontend reads that as "unknown window" and sizes the ring from the re-parsed
/// session stats, while the live count still tracks. Going silent instead would
/// freeze whatever pair was last emitted (see [`grok_window_change_usage`]).
pub(crate) fn grok_live_usage(frame: &RawFrame<'_>, context_window: Option<u64>) -> Option<(u64, u64)> {
    let used = frame
        .params
        .get("_meta")?
        .get("totalTokens")?
        .as_u64()
        .filter(|used| *used > 0)?;
    Some((used, context_window.unwrap_or(0)))
}

/// Context window for the session's CURRENT Grok model. One state read, done at
/// turn start — the answer only changes on a model switch, which cannot happen
/// mid-turn.
///
/// Resolution order mirrors `parsers::grok::build_detail` so the live ring and
/// the re-parsed history never disagree about the denominator: what Grok
/// reported for the model at session establishment, then its on-disk catalog
/// (which is where a BYO endpoint's declared window lives — that one is often
/// absent from the wire), then the id-shaped heuristic.
///
/// `None` is a real outcome, not just "no model selector": a BYO endpoint is
/// keyed by whatever id the user typed (`[model.<id>]` holds the upstream
/// model's name), so an id like `deepseek-chat` can miss the wire, the catalog,
/// and every heuristic family at once. [`grok_window_change_usage`] is what
/// keeps that from stranding a previous model's window on screen.
pub(crate) async fn grok_current_model_context_window(state: &SharedState) -> Option<u64> {
    let (model, reported) = {
        let st = state.read().await;
        let model = current_grok_model_id_from_opts(st.config_options.as_deref()?)?;
        let reported = st
            .grok_model_specs
            .as_ref()
            .and_then(|specs| specs.get(&model))
            .and_then(|spec| spec.context_window);
        (model, reported)
    };
    // Lock released: the catalog lookup below touches the filesystem.
    reported.or_else(|| {
        grok_offline_context_window(&model, &crate::parsers::grok::resolve_grok_home_dir())
    })
}

/// The window for `model` when Grok didn't report one on the wire: its on-disk
/// catalog first, then the id-shaped heuristic. Split out of
/// [`grok_current_model_context_window`] so the resolution order is testable
/// against a fixture home instead of the host's real `~/.grok`.
pub(crate) fn grok_offline_context_window(model: &str, grok_home: &Path) -> Option<u64> {
    crate::parsers::grok::grok_catalog_context_window(grok_home, model)
        .or_else(|| crate::parsers::infer_context_window_max_tokens(Some(model)))
}
