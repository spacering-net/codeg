// Calls for `commands::agent_readiness` (task B7). New calls go here, not in
// `@/lib/api`; contract types come from `@/lib/agent-contract`.
import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import { extractAppCommandError } from "@/lib/app-error"
import { openUrl } from "@/lib/platform"
import { getTransport } from "@/lib/transport"
import type { AgentType } from "@/lib/types"

/** The event every changed snapshot is published on. */
export const READINESS_CHANGED_EVENT = "agent-readiness-changed"

/** Where a candidate binary was found (DESIGN §4). */
export type CliOrigin =
  | "explicit"
  | "path"
  | "login_shell"
  | "vendor_dir"
  | "version_manager"
  | "managed"

/** Why a candidate was used or skipped. */
export type CliVerdict =
  | "used"
  | "superseded"
  | "duplicate"
  | "too_old"
  | "broken"
  | "unreadable_version"
  | "not_executable"
  | "excluded_by_source"

/** One row of the diagnostics panel. */
export interface CliCandidate {
  path: string
  version?: string | null
  origin: CliOrigin
  verdict: CliVerdict
  /** The unparsable version text, the floor, the source setting, … */
  detail?: string | null
}

export interface AgentDiagnostics {
  instance: AgentInstanceId
  /** In detection order (DESIGN §4). */
  candidates: CliCandidate[]
  /** "Update mine" for the used candidate's install method. */
  updateCommand?: string | null
  lastInstallLog?: string | null
}

/** Something an install needs first (Node.js for Pi via npm). */
export interface InstallPrerequisite {
  name: string
  met: boolean
  fix?: ReadinessFix | null
}

/** What "Install" will do, shown before it starts. */
export interface InstallPlan {
  instance: AgentInstanceId
  route: "managed_download" | "npm" | "binary_release"
  version: string
  /** The URL or package spec it comes from. */
  source: string
  /** Where it will be installed. */
  directory: string
  sizeBytes?: number | null
  /** Unmet ones block Install up front. */
  prerequisites: InstallPrerequisite[]
  /** The copyable equivalent command, when there is one. */
  command?: string | null
}

/** Every instance's snapshot, enabled and disabled. */
export function listAgentReadiness(): Promise<ReadinessSnapshot[]> {
  return getTransport().call("agent_readiness_list")
}

/**
 * Detect and probe sign-in again: `instance`, or every one. Answers the
 * snapshots of what was refreshed.
 */
export function refreshAgentReadiness(
  instance?: AgentInstanceId
): Promise<ReadinessSnapshot[]> {
  return getTransport().call("agent_readiness_refresh", {
    instance: instance ?? null,
  })
}

/**
 * Apply the snapshot's fix. "Install" answers `installing` at once; sign-in,
 * "update mine" and "choose a binary" happen in their dialogs and answer the
 * snapshot unchanged. A runtime Codeg doesn't install (Node.js) opens the page
 * to get it from, and answers `null`: nothing changed yet.
 */
export async function applyReadinessFix(
  instance: AgentInstanceId,
  fix: ReadinessFix
): Promise<ReadinessSnapshot | null> {
  try {
    return await getTransport().call<ReadinessSnapshot>(
      "agent_readiness_apply_fix",
      { instance, fix }
    )
  } catch (err) {
    const missing =
      fix === "install_runtime" ? extractAppCommandError(err) : null
    if (missing?.code !== "dependency_missing" || !missing.detail) throw err
    try {
      await openUrl(missing.detail)
    } catch {
      // The message names the page too.
      throw new Error(missing.message)
    }
    return null
  }
}

/**
 * Bring these agents to the version this build recommends, one after another.
 * Resolves once they wait for it: the readiness events say how far each is,
 * and it goes on without whoever asked.
 */
export function upgradeAgents(agents: readonly AgentType[]): Promise<void> {
  return getTransport().call("agent_readiness_upgrade", { agents })
}

/**
 * Stop the running install of the instance's agent, whichever window started
 * it. It cleans up first; the readiness event then says it is over.
 */
export function cancelAgentInstall(
  instance: AgentInstanceId
): Promise<ReadinessSnapshot> {
  return getTransport().call("agent_readiness_cancel_install", { instance })
}

/**
 * Every changed snapshot as it is published. Returns the unsubscribe
 * function at once; it also cancels a subscription still being set up.
 * `onLive` runs once events do arrive: what changed before that was missed,
 * so a caller that listed earlier lists again there.
 */
export function subscribeAgentReadiness(
  listener: (snapshot: ReadinessSnapshot) => void,
  onLive?: () => void
): () => void {
  let disposed = false
  let unsubscribe: (() => void) | null = null
  getTransport()
    .subscribe<ReadinessSnapshot>(READINESS_CHANGED_EVENT, (snapshot) => {
      if (!disposed) listener(snapshot)
    })
    .then((unsub) => {
      if (disposed) {
        unsub()
        return
      }
      unsubscribe = unsub
      onLive?.()
    })
    .catch((err: unknown) => {
      console.error("[agent-readiness] subscribe failed:", err)
    })
  return () => {
    disposed = true
    unsubscribe?.()
    unsubscribe = null
  }
}

export function getAgentInstallPlan(
  instance: AgentInstanceId
): Promise<InstallPlan> {
  return getTransport().call("agent_readiness_install_plan", { instance })
}

export function getAgentDiagnostics(
  instance: AgentInstanceId
): Promise<AgentDiagnostics> {
  return getTransport().call("agent_readiness_diagnostics", { instance })
}

/**
 * "Choose an installed binary…": `path` must be an executable file. It
 * becomes the instance's program, and detection runs again.
 */
export function chooseAgentBinary(
  instance: AgentInstanceId,
  path: string
): Promise<ReadinessSnapshot> {
  return getTransport().call("agent_readiness_choose_binary", {
    instance,
    path,
  })
}

/**
 * "Update mine" → "Run in terminal": a Codeg terminal
 * (`agent-update-<instance>`) runs the update command the backend computed;
 * readiness detects again when it exits. While it runs, the same terminal is
 * answered.
 */
export function runAgentUpdateInTerminal(
  instance: AgentInstanceId
): Promise<{ terminalId: string }> {
  return getTransport().call("agent_readiness_run_update", { instance })
}
