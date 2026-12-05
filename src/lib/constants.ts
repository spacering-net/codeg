export const CONNECTION_IDLE_TIMEOUT_MS = 1 * 60 * 1000 // 1 minute
export const IDLE_SWEEP_INTERVAL_MS = 60 * 1000 // 1 minute
// Keepalive cadence for backend idle-sweep protection. Must be tighter
// than the backend's CODEG_ACP_IDLE_TIMEOUT_SECS (default 180s) so each
// open tab gets at least one touch per backend timeout window — 30s
// gives ample safety margin under network jitter.
export const CONNECTION_KEEPALIVE_INTERVAL_MS = 30 * 1000 // 30 seconds

// ── Idle release for open tabs ──
// The keepalive below touches every held-open tab, which also keeps its agent
// process (and its MCP servers) alive forever: a tab the user opened once and
// left in the background costs a whole agent CLI for as long as the app runs.
// When this is set to a positive number of minutes, a tab that has not been
// the active tab for that long stops being touched, so the backend idle sweep
// (`CODEG_ACP_IDLE_TIMEOUT_SECS`, default 180s) can reap its agent. The tab
// stays open and re-attaches on the next click or message.
//
// Measured on a 20-core Windows 11 box: a second conversation tab keeps a
// Claude Code agent tree (claude.exe + node + MCP children) at ~310MB RSS;
// releasing it after the window frees that, and clicking the tab again
// re-attaches the same session in ~4s. 30 minutes is long enough that a tab
// the user is actually working in never gets released; 0 keeps the historical
// behaviour (every open tab stays warm forever).
export const CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES = 30
export const CONNECTION_IDLE_RELEASE_OPTIONS = [0, 10, 30, 60, 120] as const
export const CONNECTION_IDLE_RELEASE_STORAGE_KEY =
  "codeg_connection_idle_release_minutes"

// The window above bounds how *long* a background tab stays warm; this bounds
// how *many* do. Time alone cannot bound the peak: six tabs opened inside one
// window are six agent trees at once, and that is what turns into gigabytes
// (measured: ~310MB per warm agent tree on the same box, ~1.9GB for six).
// Keeping at most this many inactive-but-warm tabs bounds the peak no matter
// how fast tabs are opened; the rest re-attach in ~4s when clicked. The active
// tab is never counted and never released.
export const CONNECTION_IDLE_RELEASE_MAX_WARM_INACTIVE = 3
