import {
  OUT_REASONS,
  parsePickOutcome,
  type AgentInstanceId,
  type NoSource,
  type OutReason,
} from "@/lib/agent-contract"

/** Why a message, a connect or a switch was refused because of what the agent
 *  runs on: told by its code, never by its words. */
export type SourceError =
  /** The conversation's own can't be used, and no other is picked. */
  | { code: "source_gone"; instance?: AgentInstanceId; because: OutReason }
  /** Some could be used, but none without the user. */
  | { code: "source_ask"; candidates: AgentInstanceId[] }
  | { code: "no_source"; why: NoSource }
  /** The one picked couldn't be opened; the conversation is where it was. */
  | {
      code: "source_not_switched"
      to: AgentInstanceId
      message: string
      /** What the user has to say first: the agent began in a `mode` nobody
       *  agreed to, or it isn't known whether the message before arrived. */
      why?: "mode" | "unsettled"
      /** The mode it began in, when it says one. */
      mode?: string
    }
  /** Work still runs in the background, which switching would stop. */
  | { code: "source_busy"; tasks: string[] }

type Params = Record<string, unknown>

function record(value: unknown): Params | null {
  return typeof value === "object" && value !== null ? (value as Params) : null
}

function strings(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((entry): entry is string => typeof entry === "string")
    : []
}

function text(value: unknown): string | undefined {
  return typeof value === "string" && value !== "" ? value : undefined
}

/** `null` when `error` is about something else. */
export function parseSourceError(error: unknown): SourceError | null {
  const of = record(error)
  const params = record(of?.params) ?? {}
  switch (of?.code) {
    case "source_gone": {
      const because = OUT_REASONS.find((reason) => reason === params.because)
      return {
        code: "source_gone",
        instance: text(params.instance),
        because: because ?? "other",
      }
    }
    case "source_ask":
      return { code: "source_ask", candidates: strings(params.candidates) }
    case "no_source": {
      const outcome = parsePickOutcome({ type: "no_source", why: params.why })
      return {
        code: "no_source",
        why: outcome.type === "no_source" ? outcome.why : { type: "other" },
      }
    }
    case "source_not_switched": {
      const to = text(params.to)
      if (!to) return null
      const message = text(params.message) ?? text(of.message) ?? ""
      const { why } = params
      return {
        code: "source_not_switched",
        to,
        message,
        why: why === "mode" || why === "unsettled" ? why : undefined,
        mode: text(params.mode),
      }
    }
    case "source_busy":
      return { code: "source_busy", tasks: strings(params.tasks) }
    default:
      return null
  }
}

/** Why the conversation didn't go where it was to, in words; `null` when
 *  `error` is about something else, or gives none. */
export function whyNotSwitched(error: unknown): string | null {
  const told = parseSourceError(error)
  return told?.code === "source_not_switched" ? told.message || null : null
}
