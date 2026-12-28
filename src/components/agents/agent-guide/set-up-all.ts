import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  isReady,
  isSettling,
} from "@/components/agents/readiness-row/readiness-status"

/** The agents "Set up all" sets up: the ones Codeg runs itself and can
 *  install. */
export const SET_UP_ALL_AGENTS: readonly AgentInstanceId[] = [
  "claude_code",
  "codex",
  "pi",
  "open_code",
]

/**
 * Fixes "Set up all" applies by itself. `sign_in` goes through the sign-in
 * dialog instead; `choose_binary` (the user picks a file) and
 * `install_runtime` (a web page to get Node.js from) are left on the row, as
 * is anything this build doesn't know.
 */
const AUTOMATIC_FIXES: ReadonlySet<ReadinessFix> = new Set<ReadinessFix>([
  "enable",
  "install",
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
 * "Set up all": the instances side by side, each fixed until it's ready, it
 * needs something only the user can do, or the same fix comes back (it
 * didn't take, so the row keeps showing it). Only the sign-ins wait for each
 * other, in the order the agents get there: one dialog at a time.
 */
export async function runSetUpAll(
  instances: readonly AgentInstanceId[],
  steps: SetUpAllSteps
): Promise<void> {
  let signIns: Promise<void> = Promise.resolve()
  const signInInTurn = (instance: AgentInstanceId): Promise<void> => {
    signIns = signIns.then(async () => {
      const snapshot = steps.current(instance)
      if (steps.stopped() || !snapshot || isReady(snapshot)) return
      await steps.signIn(instance)
    })
    return signIns
  }
  await Promise.all(
    instances.map((instance) => setUp(instance, steps, signInInTurn))
  )
}

async function setUp(
  instance: AgentInstanceId,
  steps: SetUpAllSteps,
  signIn: (instance: AgentInstanceId) => Promise<void>
): Promise<void> {
  let lastFix: ReadinessFix | null = null
  for (let step = 0; step < MAX_STEPS_PER_AGENT; step++) {
    if (steps.stopped()) return
    let snapshot = steps.current(instance)
    const installing = snapshot?.install.type === "installing"
    if (snapshot && isSettling(snapshot)) {
      snapshot = await steps.settled(instance)
      if (steps.stopped()) return
    }
    if (!snapshot || isReady(snapshot)) return
    const fix = snapshot.fix
    // Cancelled on its row: starting it again is not for us to do.
    const cancelled =
      installing &&
      snapshot.install.type === "idle" &&
      (fix === "install" || fix === "use_managed")
    if (cancelled) return
    if (!fix || fix === lastFix) return
    lastFix = fix
    if (fix === "sign_in") {
      await signIn(instance)
    } else if (AUTOMATIC_FIXES.has(fix)) {
      await steps.apply(instance, fix)
    } else {
      return
    }
  }
}
