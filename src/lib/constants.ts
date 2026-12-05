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
// 0 keeps the historical behaviour (every open tab stays warm).
export const CONNECTION_IDLE_RELEASE_DEFAULT_MINUTES = 0
export const CONNECTION_IDLE_RELEASE_OPTIONS = [0, 10, 30, 60, 120] as const
export const CONNECTION_IDLE_RELEASE_STORAGE_KEY =
  "codeg_connection_idle_release_minutes"
