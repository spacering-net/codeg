import {
  type SessionCapabilities,
  parseSessionCapabilities,
} from "./capabilities"
import type { LimitHit } from "./failure"
import { isRecord } from "./guards"
import type { CredentialBinding, Timestamp } from "./ids"
import type { AgentInstanceId } from "./instance"
import type { MoveReason } from "./moves"
import { type ConfigOption, parseConfigOption } from "./option"

/**
 * A partial update of session state: an absent field leaves the value as it
 * is; the four clearable fields (`relay`, `retry`, `prompt_suggestion`,
 * `remote_control`) take `null` to clear.
 */
export interface SessionPatch {
  /** The agent's native session id changed. */
  session_id?: string
  /** A title the agent chose. */
  title?: string
  /** The whole option catalog with current values. */
  options?: ConfigOption[]
  /** The whole slash-command list. */
  commands?: SlashCommand[]
  /** The effective capabilities. */
  capabilities?: SessionCapabilities
  context_usage?: ContextUsage
  /** The credential the session runs on. */
  credential_binding?: CredentialBinding
  /** The instance the conversation is now on. */
  instance?: AgentInstanceId
  /** A usage-limit relay in progress. */
  relay?: RelayStatus | null
  /** The agent is retrying or parked on a usage limit; shown as progress. */
  retry?: RetryStatus | null
  /** The prompt the agent predicts next. */
  prompt_suggestion?: string | null
  /** Claude Remote Control on, or off (`null`). */
  remote_control?: RemoteControl | null
  /** The agent's config changed on disk; a restart picks it up. */
  config_stale?: boolean
}

export interface SlashCommand {
  name: string
  description?: string
  /** What to type after the command. */
  input_hint?: string
}

/** Tokens in the context window. */
export interface ContextUsage {
  used: number
  size: number
}

export interface RelayStatus {
  state: "moving" | "done" | "failed"
  to: AgentInstanceId
  reason: MoveReason
}

export interface RetryStatus {
  attempt?: number
  max_attempts?: number
  /** The next try; for a parked usage limit, the reset time. */
  next_at?: Timestamp
  message?: string
  /** Set while parked on a usage limit. */
  limit?: LimitHit
}

export interface RemoteControl {
  session_url?: string
  /** It started with the session on its own. */
  at_startup?: boolean
}

/**
 * A patch with its options and capabilities normalized; `null` when `value`
 * isn't one.
 */
export function parseSessionPatch(value: unknown): SessionPatch | null {
  if (!isRecord(value)) return null
  const patch = { ...(value as unknown as SessionPatch) }
  if (Array.isArray(value.options)) {
    patch.options = value.options
      .map(parseConfigOption)
      .filter((option): option is ConfigOption => option !== null)
  }
  if (value.capabilities !== undefined) {
    patch.capabilities = parseSessionCapabilities(value.capabilities)
  }
  return patch
}
