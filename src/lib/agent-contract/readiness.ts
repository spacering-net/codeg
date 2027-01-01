import { isRecord, oneOf } from "./guards"
import type { Timestamp } from "./ids"
import type { AgentInstanceId } from "./instance"

/** One instance's readiness: independent fields, each status with one fix. */
export interface ReadinessSnapshot {
  instance: AgentInstanceId
  launch: LaunchState
  auth: AuthState
  install: InstallState
  /** Hints that can coexist with `ready`. */
  advisories?: Advisory[]
  /** The one action that fixes the current status. */
  fix?: ReadinessFix
  /** The binary in use. */
  source?: BinarySource
  /** The user chose that copy; left out while Codeg finds one itself. */
  source_chosen?: boolean
  /** Its version; of a copy too old to use, when there is no other. */
  version?: string
  /** The oldest version Codeg supports. */
  min_version?: string
  /** The version of its desktop app that one comes with, for an agent that is
   *  part of an app. The app updates itself. */
  min_app_version?: string
  /** The version Codeg was tested with. */
  tested_version?: string
  /** The copyable "update mine" command. */
  update_command?: string
  /** The name of the runtime it needs and that isn't there; an older server
   *  leaves it out. */
  missing_runtime?: string
}

export type LaunchState =
  | { type: "ready" }
  | { type: "checking" }
  | { type: "blocked"; reason: BlockReason }

/** Why an instance can't launch. Open: unknown reads as `"unknown"`. */
export const BLOCK_REASONS = [
  "disabled",
  "not_installed",
  "needs_runtime",
  "too_old",
  "needs_sign_in",
  "broken",
  "unknown",
] as const
export type BlockReason = (typeof BLOCK_REASONS)[number]

/** `unknown` is never shown as signed out and never blocks launch. */
export type AuthState = "signed_in" | "signed_out" | "unknown"

export type InstallState =
  | { type: "idle" }
  /** It is upgraded once the agents before it are. */
  | { type: "queued" }
  | {
      type: "installing"
      progress?: number
      /** Bytes downloaded; never goes back within one install. */
      done?: number
      /** The download's size, when known. */
      total?: number
      /** The connection was lost; the next try is about to start. */
      retrying?: boolean
      /** `cancelAgentInstall` still stops it. */
      cancellable?: boolean
      /** Another version takes the place of the one that is there. */
      upgrading?: boolean
    }
  | { type: "failed"; log: string }

/** Open: an unknown `type` reads as `"unknown"`. */
export type Advisory =
  | { type: "update_available"; version: string }
  | { type: "held_back"; version: string }
  | { type: "rolled_back"; from: string; to: string }
  /** npm's install, `version`, isn't used: an older program at `path` is
   *  found first. Installing or upgrading changes nothing until it is gone. */
  | { type: "unused_install"; version: string; path: string }
  | { type: "credential_expiring"; at: Timestamp }
  | { type: "unknown" }

export const ADVISORY_TYPES = [
  "update_available",
  "held_back",
  "rolled_back",
  "unused_install",
  "credential_expiring",
  "unknown",
] as const satisfies readonly Advisory["type"][]

/** The one action that fixes a status. Open: unknown reads as `"unknown"`. */
export const READINESS_FIXES = [
  "enable",
  "install",
  "install_runtime",
  "use_managed",
  "update_mine",
  "sign_in",
  "repair_shared_folder",
  "choose_binary",
  // Back to Codeg finding a copy itself. Offered, never a snapshot's `fix`.
  "use_automatic",
  "unknown",
] as const
export type ReadinessFix = (typeof READINESS_FIXES)[number]

export interface BinarySource {
  /** `mine`: the user's own install; `codeg`: Codeg's managed copy. */
  origin: "mine" | "codeg"
  path?: string
}

/**
 * How the user completes a sign-in; a remote client never gets `browser`.
 * Open: an unknown `type` reads as `"unknown"`.
 */
export type SignInInteraction =
  | { type: "browser"; url: string }
  | { type: "device_code"; url: string; user_code: string }
  | { type: "paste_code"; url: string }
  | {
      type: "terminal"
      command: string
      /** The page it asks to open, once its output shows one. */
      url?: string
      /** The code it asks to enter there. */
      user_code?: string
      /** It begins with a question: the terminal has to be seen. */
      asks?: boolean
    }
  | { type: "unknown" }

export const SIGN_IN_INTERACTION_TYPES = [
  "browser",
  "device_code",
  "paste_code",
  "terminal",
  "unknown",
] as const satisfies readonly SignInInteraction["type"][]

/** Why a sign-in failed, where Codeg itself found out. */
export const SIGN_IN_FAILURES = [
  "still_signed_out",
  "command_failed",
  "no_sign_in",
  "needs_local_browser",
  "not_installed",
  /** Nobody finished it in time. */
  "timed_out",
  /** It ended, and nothing says whether somebody signed in. */
  "cannot_tell",
  /** The agent signs this account in to its own folder only. */
  "own_folder_only",
  "unknown",
] as const
export type SignInFailure = (typeof SIGN_IN_FAILURES)[number]

/** A sign-in in progress, as the sign-in dialog shows it. */
export interface SignInFlow {
  instance: AgentInstanceId
  /** Which sign-in of `instance` this is; a later one's is higher. What is
   *  done to it names it. */
  id?: number
  phase: SignInPhase
  interaction?: SignInInteraction
  error?: string
  /** What `error` says, where Codeg has words for it in every language. */
  failure?: SignInFailure
  /** While it starts: whose sign-in to the same login it waits for. */
  waiting_for?: { instance: AgentInstanceId; id: number }
  /** Codeg may not notice that it is done: the user can say so. */
  can_confirm?: boolean
}

export type SignInPhase =
  | "starting"
  | "waiting"
  | "verifying"
  | "succeeded"
  | "failed"
  | "cancelled"

/** Onboarding progress, an app setting. */
export interface OnboardingState {
  done?: boolean
  /** The section to resume at. */
  step: "welcome" | "agents" | "history" | "done"
}

export function parseAdvisory(value: unknown): Advisory {
  if (!isRecord(value)) return { type: "unknown" }
  return oneOf(value.type, ADVISORY_TYPES, "unknown") === "unknown"
    ? { type: "unknown" }
    : (value as unknown as Advisory)
}

export function parseSignInInteraction(value: unknown): SignInInteraction {
  if (!isRecord(value)) return { type: "unknown" }
  return oneOf(value.type, SIGN_IN_INTERACTION_TYPES, "unknown") === "unknown"
    ? { type: "unknown" }
    : (value as unknown as SignInInteraction)
}

/** A snapshot with its open tags normalized; `null` when it isn't one. */
export function parseReadinessSnapshot(
  value: unknown
): ReadinessSnapshot | null {
  if (!isRecord(value) || !isRecord(value.launch)) return null
  const snapshot = value as unknown as ReadinessSnapshot
  const next = { ...snapshot }
  if (snapshot.launch.type === "blocked") {
    const reason = oneOf(snapshot.launch.reason, BLOCK_REASONS, "unknown")
    next.launch = { type: "blocked", reason }
  }
  if (snapshot.advisories) {
    next.advisories = snapshot.advisories.map(parseAdvisory)
  }
  if (snapshot.fix !== undefined) {
    next.fix = oneOf(snapshot.fix, READINESS_FIXES, "unknown")
  }
  return next
}

/** A sign-in flow with its open tags normalized; `null` when it isn't one. */
export function parseSignInFlow(value: unknown): SignInFlow | null {
  if (!isRecord(value) || typeof value.instance !== "string") return null
  const flow = value as unknown as SignInFlow
  const next = { ...flow }
  if (flow.interaction !== undefined) {
    next.interaction = parseSignInInteraction(flow.interaction)
  }
  if (flow.failure !== undefined) {
    next.failure = oneOf(flow.failure, SIGN_IN_FAILURES, "unknown")
  }
  return next
}
