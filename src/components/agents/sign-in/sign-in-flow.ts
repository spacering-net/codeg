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

/** The agent that signs in inside Codeg only, never in a terminal. */
export const CODEX_KIND = "codex"

/** Another way to sign in, offered beside the one shown. */
export type OtherMethod = "code" | "terminal"

/**
 * What asking for another method sends. The backend reads its `type` and
 * fills in the rest itself.
 */
export const OTHER_METHODS: Record<OtherMethod, SignInInteraction> = {
  code: { type: "device_code", url: "", user_code: "" },
  terminal: { type: "terminal", command: "" },
}

/**
 * The other method a sign-in of `kind` showing `interaction` offers. Codex
 * has a code to enter for a browser that can't reach this computer, and no
 * terminal: `codex login` signs the account out before it asks anything.
 */
export function otherMethod(
  kind: string,
  interaction: SignInInteraction | undefined
): OtherMethod | null {
  switch (interaction?.type) {
    case "browser":
      return kind === CODEX_KIND ? "code" : "terminal"
    case "device_code":
    case "paste_code":
      return kind === CODEX_KIND ? null : "terminal"
    default:
      return null
  }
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
  // As the backend names it: Tauri takes no `@` in the name of an event, and
  // the terminal's events are named after its id.
  return `agent-sign-in-${instance.replaceAll("@", ":")}`
}
