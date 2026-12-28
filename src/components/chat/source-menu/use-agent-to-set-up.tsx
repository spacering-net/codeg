"use client"

import { useEffect, useState, type ReactNode } from "react"
import { useFormatter, useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"
import { toast } from "sonner"

import { useAgentSetup } from "@/components/agents/agent-guide"
import {
  readinessFixLabel,
  readinessStatus,
  readinessStatusText,
} from "@/components/agents/readiness-row"
import { sourceNeedOf } from "@/components/chat/source-needed/source-need"
import { SourceNeededCard } from "@/components/chat/source-needed/source-needed-card"
import { ACTION_CLASS } from "@/components/chat/stop-card/attention-card"
import {
  useSourceFixes,
  type FixHandlers,
} from "@/components/chat/stop-card/source-fixes"
import { Button } from "@/components/ui/button"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import type { AgentInstanceId, AgentOption } from "@/lib/agent-contract"
import { openSettingsWindow } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { openUrl } from "@/lib/platform"
import type { AgentType } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useSources } from "@/stores/sources-store"

import { PanelNotice } from "./panel-notice"
import { folderLimits } from "./source-state"
import { usePreview } from "./use-composer-source"

export interface UseAgentToSetUpOptions {
  /** The agent shown because it can't be used as it is; `null`: none. */
  agent: AgentType | null
  /** Any agent, for before one was shown. */
  fallback: AgentType
  /** How the conversation would go on there; `undefined` until that is read,
   *  `null` when it can't. */
  option: AgentOption | null | undefined
  /** Reads that again. Memoized. */
  readOptions: () => void
  folderId: number | null
  /** This source of it can be used now: the next message goes there. */
  onUse: (instance: AgentInstanceId) => void
  /** The way out is a dialog, or elsewhere: the panel has to close for it. */
  onLeave: () => void
}

export interface AgentToSetUp {
  /** Nothing is missing any more. */
  ready: boolean
  /** What is missing, and the ways to it; `null` while nothing is known to
   *  be. */
  missing: ReactNode
  /** Rendered by the surface: one stays open whatever becomes of the panel. */
  dialogs: ReactNode
}

/** What an agent lacks that a conversation is to go on with, told and put
 *  right in the panel it was clicked in. */
export function useAgentToSetUp({
  agent,
  fallback,
  option,
  readOptions,
  folderId,
  onUse,
  onLeave,
}: UseAgentToSetUpOptions): AgentToSetUp {
  const t = useTranslations("AgentReadiness")
  const tMenu = useTranslations("SourceMenu")
  const tList = useTranslations("AcpAgentSettings.list")
  const format = useFormatter()
  // A dialog goes on being about it once the panel is closed.
  const [last, setLast] = useState(agent)
  if (agent !== null && agent !== last) setLast(agent)
  const kind = agent ?? last ?? fallback
  const { agents } = useAcpAgents()
  const { kinds, current, error: unread } = useSources(kind)
  const setup = useAgentSetup({ enabled: agent !== null })
  const fixes = useSourceFixes(kind)
  const [failed, setFailed] = useState<{ of: AgentType; why: string } | null>(
    null
  )
  const limits = useAppWorkspaceStore((s) =>
    folderLimits(s.allFolders, folderId, kind)
  )
  const preview = usePreview(agent === null ? null : current, folderId, limits)

  const snapshot =
    setup.snapshots?.find((candidate) => candidate.instance === kind) ?? null
  const status = snapshot && readinessStatus(snapshot)
  // Signed out isn't the program's: it may run on something else.
  const installed =
    status === null || status === "ready" || status === "needs_sign_in"
  const ready = installed && option?.instance !== undefined

  // Whatever may have changed whether it can be used: it is asked again.
  useEffect(() => {
    if (agent !== null) readOptions()
  }, [agent, current, readOptions, status])

  const leaveFor = (go: () => void) => () => {
    onLeave()
    go()
  }
  const toSettings = leaveFor(() => {
    openSettingsWindow("agents", { agentType: kind }).catch((error: unknown) =>
      toast.error(toErrorMessage(error))
    )
  })
  const tell: FixHandlers = {
    onFixed: onUse,
    onGivenUp: (why) => setFailed(why ? { of: kind, why } : null),
  }

  const missing = (): ReactNode => {
    if (agent === null || ready) return null
    // Not told by halves while it is still being read.
    if (!setup.listed && !setup.loadError) return null
    if (kinds === null && !unread) return null
    const need = installed
      ? sourceNeedOf({
          current,
          source: null,
          hold: null,
          held: true,
          preview,
          limits,
        })
      : null
    if (need && current) {
      return (
        <SourceNeededCard
          embedded
          need={need}
          current={current}
          instead={null}
          note={null}
          busy={fixes.busy}
          error={failed?.of === kind ? failed.why : null}
          actions={{
            use: onUse,
            useAlways: (id) => fixes.useAlways(id, tell),
            turnOn: (id) => fixes.turnOn(id, tell),
            signIn: (id) => leaveFor(() => fixes.signIn(id, tell))(),
            changeKey: (id) => leaveFor(() => fixes.changeKey(id, tell))(),
            useFound: (which) => fixes.addFound(which, tell),
            add: (start) => leaveFor(() => fixes.add(tell, start))(),
            folder:
              folderId === null
                ? undefined
                : leaveFor(() => fixes.folder(folderId)),
            manage: toSettings,
          }}
        />
      )
    }
    if (snapshot && status && status !== "ready") {
      const { fix } = snapshot
      const moving = status === "installing" || status === "checking"
      const guide = fix === "install" ? setup.installGuide(kind) : null
      const label = guide
        ? tList("action.install_guide")
        : status === "install_failed"
          ? t("retry")
          : readinessFixLabel(t, fix, snapshot)
      const busy = setup.busy.has(kind)
      // An install by `uvx` has no plan to show first, so no dialog either.
      const inPlace =
        (fix === "install" &&
          agents.find((one) => one.agent_type === kind)?.distribution_type ===
            "uvx") ||
        (fix !== "install" && fix !== "sign_in" && fix !== "choose_binary")
      const act = () => {
        if (guide) void openUrl(guide)
        else if (fix && inPlace) setup.fix(kind, fix)
        else if (fix) leaveFor(() => setup.fix(kind, fix))()
      }
      return (
        <PanelNotice
          slot="agent-to-set-up"
          title={readinessStatusText(t, format, snapshot, status)}
          error={setup.errors[kind]}
        >
          {moving ? null : (
            <Button
              type="button"
              size="sm"
              className={ACTION_CLASS}
              disabled={busy}
              onClick={fix && label ? act : toSettings}
            >
              {busy ? <Loader2 className="animate-spin" aria-hidden /> : null}
              {(fix && label) || t("connection.openSettings")}
            </Button>
          )}
        </PanelNotice>
      )
    }
    // Known to be fine, and the answer that says so on its way.
    if (option === undefined || preview?.type === "picked") return null
    return (
      <PanelNotice slot="agent-to-set-up" title={tMenu("out.other")}>
        <Button
          type="button"
          size="sm"
          className={ACTION_CLASS}
          onClick={toSettings}
        >
          {t("connection.openSettings")}
        </Button>
      </PanelNotice>
    )
  }

  return {
    ready: agent !== null && ready,
    missing: missing(),
    dialogs: (
      <>
        {setup.dialogs}
        {fixes.dialogs}
      </>
    ),
  }
}
