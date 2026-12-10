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
// gigabytes. The active tab always stays warm; the rest are LRU by last
// user activity. A tab that sleeps reconnects with its stored session id
// when it is activated again or the composer is focused.
export const CONNECTION_WARM_TAB_LIMIT = 3
// An open but non-warm tab sleeps after this much inactivity. It is longer
// than CONNECTION_IDLE_TIMEOUT_MS (which reclaims connections no open tab
// holds) so switching back within a working session usually finds the agent
// still up, while an untouched background tab eventually releases it.
export const CONNECTION_WARM_IDLE_TIMEOUT_MS = 5 * 60 * 1000 // 5 minutes
