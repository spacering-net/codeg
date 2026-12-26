import { type JsonObject, isRecord, oneOf } from "./guards"

/**
 * What a session can do (static ∩ negotiated ∩ session-narrowed, computed on
 * the Rust side). Every field is always written; a missing or unknown one
 * reads as its least capable value, so an older writer never grants one.
 */
export interface SessionCapabilities {
  /** The fork action. */
  fork: ForkSupport
  /** Rewind / edit-and-resend and its "restore files" choice. */
  rewind: RewindSupport
  compact: boolean
  /** A mid-turn prompt is injected, or queued as the next prompt. */
  steering: SteeringMode
  steering_accepts_attachments: boolean
  /** The goal controls (pause / clear). */
  goal: boolean
  /** The background-task strip and its stop button. */
  async_tasks: boolean
  /** The composer's attachment buttons. */
  prompt: PromptCapabilities
  /** How Codeg's MCP servers reach the agent. */
  mcp_delivery: McpDelivery
  reads_own_mcp_config: boolean
  /** The agent names sessions itself. */
  own_titles: boolean
  /** Who answers approval requests. */
  approval_enforcement: ApprovalEnforcement
  reports_rate_limits: boolean
  /** The composer's context meter. */
  context_usage: ContextUsageSupport
  /** The agent carries on by itself when its background work ends. */
  resumes_after_background_work: boolean
  /** The agent may work outside any prompt turn. */
  out_of_turn_activity: boolean
}

export interface PromptCapabilities {
  image: boolean
  audio: boolean
  /** Embedded resources (file contents) rather than links only. */
  embedded_context: boolean
}

/** Ordered from least to most capable (as are the other lists below). */
export const FORK_SUPPORT = ["none", "tip", "checkpoint"] as const
export type ForkSupport = (typeof FORK_SUPPORT)[number]

export const REWIND_SUPPORT = ["none", "conversation", "files"] as const
export type RewindSupport = (typeof REWIND_SUPPORT)[number]

export const STEERING_MODES = ["queue", "inject"] as const
export type SteeringMode = (typeof STEERING_MODES)[number]

export const CONTEXT_USAGE_SUPPORT = ["none", "estimate", "report"] as const
export type ContextUsageSupport = (typeof CONTEXT_USAGE_SUPPORT)[number]

/** Not ordered; `none` is the least capable. */
export const MCP_DELIVERIES = [
  "wire",
  "config_file",
  "extension",
  "none",
] as const
export type McpDelivery = (typeof MCP_DELIVERIES)[number]

/** Not ordered; `agent` is the default. */
export const APPROVAL_ENFORCEMENTS = ["agent", "codeg"] as const
export type ApprovalEnforcement = (typeof APPROVAL_ENFORCEMENTS)[number]

/** Capabilities with every missing or unknown field at its least value. */
export function parseSessionCapabilities(value: unknown): SessionCapabilities {
  const caps: JsonObject = isRecord(value) ? value : {}
  const prompt: JsonObject = isRecord(caps.prompt) ? caps.prompt : {}
  return {
    fork: oneOf(caps.fork, FORK_SUPPORT, "none"),
    rewind: oneOf(caps.rewind, REWIND_SUPPORT, "none"),
    compact: caps.compact === true,
    steering: oneOf(caps.steering, STEERING_MODES, "queue"),
    steering_accepts_attachments: caps.steering_accepts_attachments === true,
    goal: caps.goal === true,
    async_tasks: caps.async_tasks === true,
    prompt: {
      image: prompt.image === true,
      audio: prompt.audio === true,
      embedded_context: prompt.embedded_context === true,
    },
    mcp_delivery: oneOf(caps.mcp_delivery, MCP_DELIVERIES, "none"),
    reads_own_mcp_config: caps.reads_own_mcp_config === true,
    own_titles: caps.own_titles === true,
    approval_enforcement: oneOf(
      caps.approval_enforcement,
      APPROVAL_ENFORCEMENTS,
      "agent"
    ),
    reports_rate_limits: caps.reports_rate_limits === true,
    context_usage: oneOf(caps.context_usage, CONTEXT_USAGE_SUPPORT, "none"),
    resumes_after_background_work: caps.resumes_after_background_work === true,
    out_of_turn_activity: caps.out_of_turn_activity === true,
  }
}
