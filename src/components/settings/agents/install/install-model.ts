import type { Installing } from "@/components/agents/readiness-row"
import type { ReadinessFix, ReadinessSnapshot } from "@/lib/agent-contract"

/** Where a snapshot came from: a pushed event, or the answer to a request. */
export type SnapshotSource = "event" | "response"

/**
 * Whether `next` replaces `current`, the install's last known snapshot.
 *
 * A pushed event is always the newest word. A request's answer can be
 * overtaken by events sent while it was in flight, so once an event has
 * arrived, an answer still saying "installing" is old news: it would move the
 * progress back, or an install that already ended back to running.
 */
export function acceptInstallSnapshot(
  current: ReadinessSnapshot | null,
  next: ReadinessSnapshot,
  source: SnapshotSource
): boolean {
  if (source === "event" || !current) return true
  return next.install.type !== "installing"
}

/** What the install dialog shows once Install was pressed in it. */
export type InstallView =
  | { phase: "plan" }
  /** Without `install` nothing has answered yet. */
  | { phase: "installing"; install?: Installing }
  | { phase: "succeeded" }
  | { phase: "failed"; log: string | null; error: string | null }

export interface InstallRun {
  /** Install was pressed in this dialog. */
  started: boolean
  /** The install request hasn't answered yet. */
  pending: boolean
  /** The instance's latest accepted snapshot since Install was pressed. */
  snapshot: ReadinessSnapshot | null
  /** Why the install request itself failed. */
  error: string | null
}

/**
 * The install's state, read from the readiness snapshot: running while it
 * says `installing` (or nothing has answered yet), failed with its log, back
 * to the plan when it was cancelled (it is over and the agent still isn't
 * there), otherwise done.
 */
export function installView(run: InstallRun): InstallView {
  if (!run.started) return { phase: "plan" }
  if (run.error !== null) {
    return { phase: "failed", log: null, error: run.error }
  }
  const install = run.snapshot?.install
  if (install?.type === "installing") {
    return { phase: "installing", install }
  }
  if (install?.type === "failed") {
    return { phase: "failed", log: install.log, error: null }
  }
  if (run.pending || !run.snapshot) return { phase: "installing" }
  const launch = run.snapshot.launch
  return launch.type === "blocked" && launch.reason === "not_installed"
    ? { phase: "plan" }
    : { phase: "succeeded" }
}

/**
 * The readable reason in an install log: its last non-empty line, which is
 * where installers and Codeg's own steps put the error. `null` when the log
 * is empty.
 */
export function failureReason(log: string | null): string | null {
  if (!log) return null
  const lines = log
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
  return lines.length > 0 ? lines[lines.length - 1] : null
}

/**
 * Fixes a prerequisite can apply straight from the install dialog. The rest
 * (installing the agent itself, choosing a binary, signing in) are flows of
 * their own, not a step before an install.
 */
export type DirectFix = Extract<
  ReadinessFix,
  | "enable"
  | "install_runtime"
  | "use_managed"
  | "update_mine"
  | "repair_shared_folder"
>

export function directFix(
  fix: ReadinessFix | null | undefined
): DirectFix | null {
  switch (fix) {
    case "enable":
    case "install_runtime":
    case "use_managed":
    case "update_mine":
    case "repair_shared_folder":
      return fix
    default:
      return null
  }
}

/** What choosing a binary came to, read from the snapshot it returned. */
export type ChooseResult = "used" | "too_old" | "broken" | "not_found"

/**
 * A binary that is too old, known broken or not runnable is a result to show
 * and choose again from; anything else (ready, or a step left such as signing
 * in, which the agent's row shows) means Codeg uses it.
 */
export function chooseResult(snapshot: ReadinessSnapshot): ChooseResult {
  const launch = snapshot.launch
  if (launch.type !== "blocked") return "used"
  switch (launch.reason) {
    case "too_old":
      return "too_old"
    case "broken":
      return "broken"
    case "not_installed":
      return "not_found"
    default:
      return "used"
  }
}
