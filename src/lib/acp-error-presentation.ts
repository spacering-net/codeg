import { extractAppCommandError } from "@/lib/app-error"

/**
 * What an ACP `error` event is, keyed on its stable `code` — which decides
 * what it leaves behind besides its notification.
 *
 * The backend raises one `error` event for very different things: a turn that
 * failed, an agent process that died, a mode switch the agent refused, an image
 * Grok dropped. Every one the user should hear about is a notification (a toast,
 * recorded in the status-bar alert list — see `lib/notify`); none is a strip
 * under the composer, which is kept for what is still in progress. They differ
 * in what else happens:
 *
 * - `session` — this session's state went wrong (the turn, the connection, the
 *   restore). It also becomes the session's current error (`conn.error`, read
 *   by the connection-status popover) until the next prompt, and an
 *   `error`-level one raises an OS notification for a user who is away.
 * - `action` — the answer to something the user just did (switch mode, pick a
 *   model or option, pause a goal, attach an image). The notification is all:
 *   no session state, no OS notification — the user is looking already.
 * - `transcript` — already shown by a card in the transcript; nothing at all.
 *   The backend still raises the `error` for readers that only see the event
 *   stream (chat-channel bridges, the pet), not for the app.
 *
 * Unknown and absent codes take the conservative default, a `session` error, so
 * a failure the table does not know about is never demoted.
 */

export type AcpErrorKind = "session" | "action" | "transcript"
export type AcpErrorLevel = "error" | "warning"

export interface AcpErrorRoute {
  kind: AcpErrorKind
  level: AcpErrorLevel
  /**
   * The localized text for this code does NOT include the backend's raw
   * message, so the raw message rides along as the notification's second line
   * instead of being lost.
   */
  rawAsDetail: boolean
  /** The fix lives in the agent's own settings panel (install, update,
   *  configure), so the notification offers to open it. */
  opensAgentSettings?: boolean
}

const DEFAULT_ROUTE: AcpErrorRoute = {
  kind: "session",
  level: "error",
  rawAsDetail: false,
}

const ROUTES: Readonly<Record<string, AcpErrorRoute>> = {
  // The agent's own runtime is too old for the adapter codeg pins, so no
  // session opens until it is updated. The backend's message says which version
  // is needed and how to get it; the agent's settings panel is where to do it.
  agent_runtime_outdated: {
    kind: "session",
    level: "error",
    rawAsDetail: true,
    opensAgentSettings: true,
  },
  // The session is not on the connection it was started for, so nothing was
  // sent. The backend's message names what to look at.
  source_not_in_effect: {
    kind: "session",
    level: "error",
    rawAsDetail: true,
    opensAgentSettings: true,
  },
  // The agent could not list its models, so the session was closed before a
  // message was sent. The localized line says it all.
  no_model_listed: { kind: "session", level: "error", rawAsDetail: false },
  // The answer to the folder's trust question the user was just asked: the
  // composer says what to do next, and nobody needs calling back for it.
  workspace_trust_declined: {
    kind: "session",
    level: "warning",
    rawAsDetail: false,
  },
  // The session could not be restored and the agent started a new one. It is
  // the session's state from here on — the agent no longer has the earlier
  // context — but not a failure of anything the user can retry: amber, and no
  // OS notification.
  session_load_fallback: {
    kind: "session",
    level: "warning",
    rawAsDetail: true,
  },
  // Verdicts on a selector the user just changed. The selector itself snaps
  // back (or keeps the agent's value), so the notification only says why.
  set_mode_failed: { kind: "action", level: "error", rawAsDetail: true },
  set_config_option_failed: {
    kind: "action",
    level: "error",
    rawAsDetail: true,
  },
  grok_model_switch_incompatible_agent: {
    kind: "action",
    level: "warning",
    rawAsDetail: false,
  },
  goal_control_failed: { kind: "action", level: "error", rawAsDetail: true },
  // Grok dropped an attached image before sending the prompt. The turn still
  // runs; the user needs to know the model never saw that image.
  image_dropped: { kind: "action", level: "warning", rawAsDetail: true },
  // A grok compaction that failed: the transcript's compaction card shows it
  // in its failed state, with the reason.
  compaction_failed: {
    kind: "transcript",
    level: "warning",
    rawAsDetail: false,
  },
}

export function routeAcpError(code: string | null | undefined): AcpErrorRoute {
  return (code && ROUTES[code]) || DEFAULT_ROUTE
}

/** The codes of `session_load_failed`: the agent is up, but would not open the
 *  saved session. */
const SESSION_LOAD_FAILURES: ReadonlySet<string> = new Set([
  "resource_not_found",
  "session_unavailable",
  "session_archived",
  "session_busy",
  "provider_mismatch",
  "permissions_mismatch",
  "session_other_folder",
])

export function isSessionLoadFailure(code: string | null): code is string {
  return code !== null && SESSION_LOAD_FAILURES.has(code)
}

/** The server's `connect_error` names its reason under this `i18n_key`. */
const CONNECT_CODE_PREFIX = "acpConnect."

/**
 * The code a failed `acp_connect` gives its reason by: that of the `error` or
 * `session_load_failed` event the connection raised, which a web client never
 * saw. Null when it gives none — on the desktop always: there the reason is a
 * plain string, and the events do arrive.
 */
export function connectErrorCode(error: unknown): string | null {
  const key = extractAppCommandError(error)?.i18n_key
  return key?.startsWith(CONNECT_CODE_PREFIX)
    ? key.slice(CONNECT_CODE_PREFIX.length)
    : null
}

/** OS notifications are for a session that broke while the user was away —
 *  not for warnings, and not for the answer to a click. */
export function acpErrorNotifiesDesktop(route: AcpErrorRoute): boolean {
  return route.kind === "session" && route.level === "error"
}

/**
 * codeg's verdict on a turn that ended badly (`turn_failed_refusal`,
 * `turn_failed_empty`, …). Raised at the turn's end, so it is the SAME failure
 * as any typed account the adapter published during that turn (claude's and
 * codex's AIR terminal records) — the two are told as one notification.
 */
export function isTurnFailureCode(code: string | null | undefined): boolean {
  return typeof code === "string" && code.startsWith("turn_failed_")
}

/**
 * The verdicts that mean the turn FAILED — nothing came back, or the agent
 * would not run it, or the reply was cut off at the model's output token limit
 * (reasoning can use all of it, leaving no reply at all), or the conversation
 * no longer fits the context window — as opposed to one
 * that ended early WITH output (`turn_failed_refusal`,
 * `turn_failed_max_turn_requests`). A failed turn closes with a failure line in
 * the transcript, as it does on reload from the agent's own record.
 */
const FAILED_TURN_VERDICTS: ReadonlySet<string> = new Set([
  "turn_failed_auth_required",
  "turn_failed_empty",
  "turn_failed_empty_protocol",
  "turn_failed_empty_metadata",
  "turn_failed_max_tokens",
  "turn_failed_context_full",
  "turn_failed_unknown",
])

export function isFailedTurnVerdict(code: string | null | undefined): boolean {
  return typeof code === "string" && FAILED_TURN_VERDICTS.has(code)
}

/**
 * The agent's own words in a prompt it rejected. The backend reports such a
 * rejection with no code and its message through `AcpError::protocol`, whose
 * Display prefixes it (`ACP protocol error: …`).
 */
export function rejectedPromptText(message: string): string {
  return message.replace(/^ACP protocol error:\s*/, "")
}

/** A `workspace_trust_declined` message: `HostError::TrustDeclined`'s Display
 *  text (`the folder {path} is not trusted`). */
const TRUST_DECLINED = /^the folder ([\s\S]+) is not trusted$/

/** The folder of a `workspace_trust_declined` message, or null when the
 *  message is not one. */
export function declinedTrustFolder(message: string): string | null {
  return TRUST_DECLINED.exec(message)?.[1] ?? null
}

/** The fixed start of a `cursor_workspace_trust_required` message: the
 *  backend's `AcpError::CursorWorkspaceTrustRequired` Display text. */
const CURSOR_TRUST_REQUIRED_PREFIX = "Cursor workspace trust required: "

/**
 * The folder Cursor refused to open a session in, read back from a
 * `cursor_workspace_trust_required` message (everything after its fixed
 * prefix, verbatim — a path may hold spaces, colons and backslashes), or null
 * when the message is not one.
 */
export function cursorUntrustedFolder(message: string): string | null {
  if (!message.startsWith(CURSOR_TRUST_REQUIRED_PREFIX)) return null
  const path = message.slice(CURSOR_TRUST_REQUIRED_PREFIX.length)
  return path.length > 0 ? path : null
}
