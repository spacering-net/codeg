"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useAgentInstallStream } from "@/hooks/use-agent-install-stream"
import {
  getInstallErrorHintKey,
  isInstallCancelled,
} from "@/lib/agent-install-error"
import {
  acpClearBinaryCache,
  acpDetectAgentLocalVersion,
  acpDownloadAgentBinary,
  acpInstallUvTool,
  acpPrepareNpxAgent,
  acpUninstallAgent,
  acpUpdateSystemAgent,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { AcpAgentInfo, AgentType } from "@/lib/types"
import { randomUUID } from "@/lib/utils"

import type { RunningActionKind } from "./checks"

export interface AgentInstaller {
  /** The one agent whose package is being changed: they take turns. */
  running: { agentType: AgentType; kind: RunningActionKind } | null
  /** What the last run printed, of the agent it was for. */
  log: { agentType: AgentType; lines: string[] } | null
  /** Resolves once it is over, whatever came of it. `version`: another one
   *  than the recommended. */
  run: (
    agent: AcpAgentInfo,
    kind: RunningActionKind,
    version?: string
  ) => Promise<void>
}

/** What brings an agent Codeg installs to the recommended version. */
export function upgradeKind(agent: AcpAgentInfo): RunningActionKind {
  return agent.distribution_type === "binary" ? "upgrade_binary" : "upgrade_npx"
}

/** What takes it off this computer; `null`: Codeg didn't put it there. */
export function uninstallKind(agent: AcpAgentInfo): RunningActionKind | null {
  switch (agent.distribution_type) {
    case "binary":
      return "uninstall_binary"
    case "npx":
    case "uvx":
    case "native":
      return "uninstall_npx"
    default:
      return null
  }
}

/** Carries it out; answers the version there is afterwards, `undefined` when
 *  that has to be looked up. */
async function carryOut(
  agent: AcpAgentInfo,
  kind: RunningActionKind,
  version: string | null,
  taskId: string
): Promise<string | null | undefined> {
  const { agent_type: agentType, registry_version: recommended } = agent
  switch (kind) {
    case "install_uv":
      await acpInstallUvTool(taskId)
      return undefined
    case "upgrade_system":
      return acpUpdateSystemAgent(agentType, taskId)
    case "uninstall_binary":
    case "uninstall_npx":
      await acpUninstallAgent(agentType, taskId)
      return null
    case "install_npx":
      return acpPrepareNpxAgent(agentType, recommended, taskId, false, null)
    case "upgrade_npx":
      return acpPrepareNpxAgent(agentType, recommended, taskId, true, null)
    case "download_binary":
    case "upgrade_binary":
    case "redownload_binary":
      break
    case "custom_install":
    case "upgrade_latest":
      if (agent.distribution_type !== "binary") {
        return acpPrepareNpxAgent(agentType, recommended, taskId, true, version)
      }
  }
  // The newest one there is would be used, not the one asked for.
  if (kind !== "download_binary") await acpClearBinaryCache(agentType)
  await acpDownloadAgentBinary(agentType, taskId, version)
  return undefined
}

function isUninstall(kind: RunningActionKind): boolean {
  return kind === "uninstall_binary" || kind === "uninstall_npx"
}

/** Installs, upgrades and removes agents' packages: Codeg's own copies of
 *  them, or what an agent of the user's needs. */
export function useInstaller({
  update,
  onDone,
}: {
  update: (agentType: AgentType, known: Partial<AcpAgentInfo>) => void
  /** Something changed on this computer: look at the agent again. */
  onDone: (agentType: AgentType) => Promise<void>
}): AgentInstaller {
  const t = useTranslations("AcpAgentSettings")
  const { logs, start, reset } = useAgentInstallStream()
  const [running, setRunning] = useState<AgentInstaller["running"]>(null)
  const [logOf, setLogOf] = useState<AgentType | null>(null)
  // Two clicks before the first one has rendered.
  const busy = useRef(false)
  useEffect(() => () => reset(), [reset])

  const run = useCallback(
    async (agent: AcpAgentInfo, kind: RunningActionKind, version?: string) => {
      if (busy.current) return
      busy.current = true
      const { agent_type: agentType, installed_version: before } = agent
      setRunning({ agentType, kind })
      setLogOf(agentType)
      const removing = isUninstall(kind)
      const name = kind === "install_uv" ? "uv" : agent.name
      const action =
        kind === "custom_install"
          ? t("actions.customInstall")
          : kind.startsWith("upgrade") || kind === "redownload_binary"
            ? t("actions.upgrade")
            : t("actions.install")
      try {
        const taskId = randomUUID()
        await start(taskId)
        let now = await carryOut(agent, kind, version ?? null, taskId)
        await onDone(agentType)
        if (now === undefined) now = await acpDetectAgentLocalVersion(agentType)
        if (kind === "install_uv") {
          toast.success(t("toasts.agentActionCompleted", { name, action }))
          return
        }
        update(agentType, { installed_version: now })
        if (removing) {
          toast.success(t("toasts.uninstallCompleted", { name }), {
            description: t("toasts.localVersionRemoved"),
          })
        } else if (kind === "upgrade_system" && now && now === before) {
          // Its updater answers the same whether there was a newer one or not.
          toast.success(
            t("toasts.systemAgentAlreadyLatest", { name, version: now })
          )
        } else {
          toast.success(t("toasts.agentActionCompleted", { name, action }), {
            description: now
              ? t("toasts.localVersion", { version: now })
              : t("toasts.installCompletedVersionLater"),
          })
        }
      } catch (err) {
        const message = toErrorMessage(err)
        // Stopped by the user: what was there before still is.
        if (isInstallCancelled(message)) return
        console.error("[Settings] package action failed:", err)
        const hint = getInstallErrorHintKey(message)
        toast.error(
          removing
            ? t("toasts.uninstallFailed", { name })
            : t("toasts.agentActionFailed", { name, action }),
          { description: hint ? t(hint, { name }) : message }
        )
        // What was there may be gone already.
        await acpDetectAgentLocalVersion(agentType).then(
          (found) => update(agentType, { installed_version: found }),
          () => {}
        )
        await onDone(agentType)
      } finally {
        busy.current = false
        setRunning(null)
      }
    },
    [onDone, start, t, update]
  )

  return {
    running,
    log: logOf && logs.length > 0 ? { agentType: logOf, lines: logs } : null,
    run,
  }
}
