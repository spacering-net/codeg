export const CONNECTION_IDLE_TIMEOUT_MS = 1 * 60 * 1000 // 1 minute
export const IDLE_SWEEP_INTERVAL_MS = 60 * 1000 // 1 minute
// Keepalive cadence for backend idle-sweep protection. Must be tighter
// than the backend's CODEG_ACP_IDLE_TIMEOUT_SECS (default 180s) so each
// warm tab gets at least one touch per backend timeout window — 30s
// gives ample safety margin under network jitter.
export const CONNECTION_KEEPALIVE_INTERVAL_MS = 30 * 1000 // 30 seconds
// How many open conversation tabs stay warm. Each warm tab pins a full
// agent process tree (~250-300 MiB PSS for Claude) plus its MCP servers,
// so keeping every open tab warm is what turns five sessions into
// gigabytes. Only the active tab stays warm (plus any tab with a running
// turn, background work or Remote Control). A tab that sleeps reconnects with
// its stored session id when it is activated again or the composer is focused.
export const CONNECTION_WARM_TAB_LIMIT = 1
// An open but non-warm tab sleeps after this much inactivity. It is longer
// than CONNECTION_IDLE_TIMEOUT_MS (which reclaims connections no open tab
// holds) so switching back within a working session usually finds the agent
// still up, while an untouched background tab eventually releases it.
export const CONNECTION_WARM_IDLE_TIMEOUT_MS = 2 * 60 * 1000 // 2 minutes
// Even the active tab stops being touched after this much user inactivity, so
// an idle workspace releases its last agent. The composer stays editable (it
// connects on focus/send), and a busy tab is always exempt.
export const CONNECTION_ACTIVE_WARM_TIMEOUT_MS = 2 * 60 * 1000 // 2 minutes

// Idle context compaction. Claude Code's own idle compaction does not run for
// the SDK entrypoint codeg drives, so a long interactive session re-sends a
// growing prefix every turn until the model's own hard limit. T3 compacts at
// 100k tokens; this does the same through the agent's advertised `/compact`
// command, after a short idle so it never races a user's turn.
// Absolute fallback for a session that has not reported its window yet.
export const IDLE_COMPACTION_MIN_USED_TOKENS = 80_000
export const IDLE_COMPACTION_IDLE_MS = 30 * 1000 // 30 seconds
export const IDLE_COMPACTION_COOLDOWN_MS = 5 * 60 * 1000 // 5 minutes

// Auto-compaction is configured per conversation as a share of the window the
// session reports (80k is 40 % of 200k but 8 % of 1M). The default keeps the
// previous 80k-on-200k behaviour and scales it to larger windows; a user can
// raise or lower it per chat in the composer's context popover.
export const AUTO_COMPACT_DEFAULT_PERCENT = 40
export const AUTO_COMPACT_MIN_PERCENT = 10
export const AUTO_COMPACT_MAX_PERCENT = 95
// Never arm below this many tokens even if the ratio says so (a tiny window).
export const AUTO_COMPACT_MIN_TRIGGER_TOKENS = 10_000
