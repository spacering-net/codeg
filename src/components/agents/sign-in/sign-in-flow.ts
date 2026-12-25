import type {
  AgentInstanceId,
  SignInFlow,
  SignInInteraction,
  SignInPhase,
} from "@/lib/agent-contract"

/** Phases after which the backend is done with a flow. */
export function isFinished(phase: SignInPhase): boolean {
  return phase === "succeeded" || phase === "failed" || phase === "cancelled"
}

const PHASE_ORDER: Record<SignInPhase, number> = {
  starting: 0,
  waiting: 1,
  verifying: 2,
  succeeded: 3,
  failed: 3,
  cancelled: 3,
}

/** Where a flow came from: a pushed event, or the answer to a request. */
export type FlowSource = "event" | "response"

/**
 * Whether `next` replaces `current`, the backend's last word on this attempt.
 *
 * A finished flow stays finished: only the user starts another one. A pushed
 * event is always the newest word. A request's answer can be overtaken by
 * events sent while it was in flight, so it never moves the flow back a phase
 * (an answer in the same phase still lands: "that code didn't work" is a
 * `waiting` flow with an `error`).
 */
export function acceptFlow(
  current: SignInFlow | null,
  next: SignInFlow,
  source: FlowSource
): boolean {
  if (!current) return true
  if (isFinished(current.phase)) return false
  return (
    source === "event" || PHASE_ORDER[next.phase] >= PHASE_ORDER[current.phase]
  )
}

/**
 * The method "Use a terminal instead" asks for. The backend reads its `type`
 * and fills in the command itself.
 */
export const TERMINAL_FALLBACK: SignInInteraction = {
  type: "terminal",
  command: "",
}

/** Whether a flow showing `interaction` offers "Use a terminal instead". */
export function offersTerminalFallback(
  interaction: SignInInteraction | undefined
): boolean {
  return (
    interaction?.type === "browser" ||
    interaction?.type === "device_code" ||
    interaction?.type === "paste_code"
  )
}

export type TerminalInteraction = Extract<
  SignInInteraction,
  { type: "terminal" }
>

/**
 * The id of the PTY the backend started for a `terminal` sign-in.
 *
 * The contract's `terminal` interaction names only the command; until it also
 * carries the PTY's id as `terminal_id`, both sides key the PTY off the
 * instance.
 */
export function signInTerminalId(
  instance: AgentInstanceId,
  interaction: TerminalInteraction
): string {
  if (
    "terminal_id" in interaction &&
    typeof interaction.terminal_id === "string" &&
    interaction.terminal_id
  ) {
    return interaction.terminal_id
  }
  return `agent-sign-in-${instance}`
}
