// Calls for `commands::agent_auth` (task B8): signing an agent instance in
// without leaving the page. New calls go here, not in `@/lib/api`; contract
// types come from `@/lib/agent-contract`. The backend decides per request
// whether the client is on this computer; a remote client is never offered
// `browser`, so the UI just renders the `SignInFlow` it gets.
import {
  type AgentInstanceId,
  type SignInFlow,
  type SignInInteraction,
  parseSignInFlow,
} from "@/lib/agent-contract"
import { subscribe } from "@/lib/platform"
import { getTransport } from "@/lib/transport"

/** The event every change of a sign-in flow goes out on. */
export const AGENT_SIGN_IN_FLOW_EVENT = "agent-sign-in-flow"

function readFlow(value: unknown): SignInFlow {
  const flow = parseSignInFlow(value)
  if (!flow) throw new Error("The backend sent an unreadable sign-in flow")
  return flow
}

/**
 * Start signing `instance` in, or get the flow already running for it.
 * `interaction: { type: "terminal", … }` asks for the terminal sign-in (its
 * `command` is ignored: the backend builds it); otherwise the agent picks the
 * method. Follow the flow with {@link subscribeAgentSignIn}.
 */
export async function startAgentSignIn(
  instance: AgentInstanceId,
  interaction?: SignInInteraction
): Promise<SignInFlow> {
  const value = await getTransport().call<unknown>("agent_auth_start", {
    instance,
    interaction: interaction ?? null,
  })
  return readFlow(value)
}

/**
 * Hand the code the user pasted (`paste_code`) to the running sign-in. A
 * refused code fails the call and leaves the flow waiting for another.
 */
export async function submitAgentSignInCode(
  instance: AgentInstanceId,
  code: string
): Promise<SignInFlow> {
  const value = await getTransport().call<unknown>("agent_auth_submit_code", {
    instance,
    code,
  })
  return readFlow(value)
}

/** How the instance's sign-in stands, or how its last one ended; `null`: the
 *  backend knows of none. */
export async function getAgentSignIn(
  instance: AgentInstanceId
): Promise<SignInFlow | null> {
  const value = await getTransport().call<unknown>("agent_auth_flow", {
    instance,
  })
  return value == null ? null : readFlow(value)
}

/** Cancel the running sign-in; nothing when none runs. */
export async function cancelAgentSignIn(
  instance: AgentInstanceId
): Promise<void> {
  await getTransport().call<void>("agent_auth_cancel", { instance })
}

/**
 * Every sign-in flow change, of every instance. Payloads that don't read as
 * a flow are skipped. Returns the unsubscribe function, effective at once.
 */
export function subscribeAgentSignIn(
  cb: (flow: SignInFlow) => void
): () => void {
  let cancelled = false
  let off: (() => void) | undefined
  subscribe<unknown>(AGENT_SIGN_IN_FLOW_EVENT, (payload) => {
    if (cancelled) return
    const flow = parseSignInFlow(payload)
    if (flow) cb(flow)
  })
    .then((unsubscribe) => {
      if (cancelled) unsubscribe()
      else off = unsubscribe
    })
    .catch(() => {})
  return () => {
    cancelled = true
    off?.()
  }
}
