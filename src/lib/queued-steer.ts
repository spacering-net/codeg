import {
  heldPromptOf,
  PromptDeniedError,
  type HeldPrompt,
} from "@/lib/extensions/acp-compat"
import { isNoActiveTurnRejection } from "@/lib/turn-busy"

export async function deliverQueuedSteer(
  steer: () => Promise<unknown>,
  prioritize: () => void,
  /** The backend admitted the row but the turn ended first, and it holds the
   *  prompt for the next send (plan §7.3): the row takes the handle and the
   *  approved display copy, before it is prioritized. */
  hold?: (held: HeldPrompt) => void
): Promise<boolean> {
  try {
    await steer()
    return true
  } catch (error) {
    // An extension's refusal is never the turn-end race, whatever its
    // reason says.
    if (error instanceof PromptDeniedError) throw error
    if (!isNoActiveTurnRejection(error)) throw error
    const held = heldPromptOf(error)
    if (held) hold?.(held)
    // Keep the row queued. The existing flush owns readiness, mode selection,
    // optimistic messages and busy retries; this path must not send a prompt.
    prioritize()
    return false
  }
}
