import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  isReady,
  isSettling,
} from "@/components/agents/readiness-row/readiness-status"

/**
 * Fixes "Set up all" applies by itself. `sign_in` goes through the sign-in
 * dialog instead; `choose_binary` needs the user to pick a file and is left
 * on the row, as is anything this build doesn't know.
 */
const AUTOMATIC_FIXES: ReadonlySet<ReadinessFix> = new Set<ReadinessFix>([
  "enable",
  "install",
  "install_runtime",
  "use_managed",
  "update_mine",
  "repair_shared_folder",
])

/** Enough for the longest chain: turn on → install → sign in. */
const MAX_STEPS_PER_AGENT = 4

export interface SetUpAllSteps {
  /** The instance's latest snapshot. */
  current(instance: AgentInstanceId): ReadinessSnapshot | undefined
  /** Resolves once the instance's install or check is over. */
  settled(instance: AgentInstanceId): Promise<ReadinessSnapshot | undefined>
  /** Applies a fix; resolves once the backend answered (fails quietly). */
  apply(instance: AgentInstanceId, fix: ReadinessFix): Promise<void>
  /** Opens the sign-in dialog; resolves once the user closed it. */
  signIn(instance: AgentInstanceId): Promise<void>
  /** The user stopped the run. */
  stopped(): boolean
}

/**
 * "Set up all": every instance in order, each fixed until it's ready, it
 * needs something only the user can do, or the same fix comes back (it
 * didn't take, so the row keeps showing it). One agent at a time, so sign-in
 * dialogs come one after another.
 */
export async function runSetUpAll(
  instances: readonly AgentInstanceId[],
  steps: SetUpAllSteps
): Promise<void> {
  for (const instance of instances) {
    let lastFix: ReadinessFix | null = null
    for (let step = 0; step < MAX_STEPS_PER_AGENT; step++) {
      if (steps.stopped()) return
      let snapshot = steps.current(instance)
      if (snapshot && isSettling(snapshot)) {
        snapshot = await steps.settled(instance)
        if (steps.stopped()) return
      }
      if (!snapshot || isReady(snapshot)) break
      const fix = snapshot.fix
      if (!fix || fix === lastFix) break
      if (fix === "sign_in") {
        lastFix = fix
        await steps.signIn(instance)
      } else if (AUTOMATIC_FIXES.has(fix)) {
        lastFix = fix
        await steps.apply(instance, fix)
      } else {
        break
      }
    }
  }
}
