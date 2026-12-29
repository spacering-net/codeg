"use client"

import { useEffect, useMemo, useState } from "react"
import { ArrowUp, ArrowUpCircle, Bot, Check, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { AgentIcon } from "@/components/agent-icon"
import { STATUS_BAR_LABEL } from "@/components/layout/status-bar-layout"
import {
  setWaiting,
  useAgentUpdates,
  type AgentUpdate,
} from "@/components/layout/use-agent-updates"
import {
  useAppUpdate,
  type UpdateContextValue,
} from "@/components/providers/update-provider"
import { useProgramText } from "@/components/settings/agents/page/row-text"
import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import type { AcpAgentInfo } from "@/lib/types"
import {
  putOffAgentUpdatesStorageKey,
  readAnnouncedAgentUpdates,
  readPutOffAgentUpdates,
  writeAnnouncedAgentUpdates,
  writePutOffAgentUpdates,
  type AgentVersions,
} from "@/lib/update-check-storage"
import { cn } from "@/lib/utils"

/** Whether the app offers an update of its own, or is at it. The versions it
 *  recommends of the agents come with it, so that goes first. */
function goesFirst(app: UpdateContextValue | null): boolean {
  if (!app) return false
  const { available, dismissedVersion, isBusy, state } = app
  return (
    isBusy ||
    state.status === "ready_to_restart" ||
    (available !== null && available.version !== dismissedVersion)
  )
}

function versionsOf(updates: readonly AgentUpdate[]): AgentVersions {
  const versions: Record<string, string> = {}
  for (const { agent, newer } of updates) {
    if (newer) versions[agent.agent_type] = newer
  }
  return versions
}

/** Whether every one of them is in `versions`, at the version on offer. */
function areAllIn(
  updates: readonly AgentUpdate[],
  versions: AgentVersions
): boolean {
  return updates.every(
    ({ agent, newer }) => versions[agent.agent_type] === newer
  )
}

/**
 * The agents a newer version can be had of, beside the app's own update: a
 * pill that says how many, and a popover to upgrade one or all of them. Which
 * they are, and how they are upgraded, is the agents' settings' to say.
 *
 * The popover opens by itself once after the start, when there is a version it
 * hasn't shown yet and the app has no update of its own to speak of. Those put
 * off leave a quiet icon.
 */
export function StatusBarAgentUpdates() {
  const t = useTranslations("AcpAgentSettings")
  const tBar = useTranslations("Folder.statusBar.agentUpdates")
  const tApp = useTranslations("SystemSettings")
  const tCommon = useTranslations("Folder.common")
  const { updates, waiting, forgetDone, upgrade, asking } = useAgentUpdates()
  const offered = useMemo(
    () => updates.filter(({ state }) => state === "offered"),
    [updates]
  )
  const underWay = updates.filter(
    ({ state }) => state === "queued" || state === "running"
  ).length

  const [putOff, setPutOff] = useState(readPutOffAgentUpdates)
  // Another window put them off.
  useEffect(() => {
    const onStorage = ({ key }: StorageEvent) => {
      if (key === null || key === putOffAgentUpdatesStorageKey()) {
        setPutOff(readPutOffAgentUpdates())
      }
    }
    window.addEventListener("storage", onStorage)
    return () => window.removeEventListener("storage", onStorage)
  }, [])

  const [open, setOpen] = useState(false)
  // What had been announced before it opened by itself; `null` once the user
  // did something about it, or opened it.
  const [openedOver, setOpenedOver] = useState<AgentVersions | null>(null)
  const [askedAll, setAskedAll] = useState(false)

  const app = useAppUpdate()
  const appFirst = goesFirst(app)
  // It gives way in the same paint the app's popover opens in.
  const [wasAppFirst, setWasAppFirst] = useState(appFirst)
  if (wasAppFirst !== appFirst) {
    setWasAppFirst(appFirst)
    if (appFirst) setOpen(false)
  }
  if (open && updates.length === 0) {
    setOpen(false)
    setOpenedOver(null)
  }

  const mayOpen = waiting && !open && !appFirst && !app?.checking
  useEffect(() => {
    if (!mayOpen) return
    setWaiting(false)
    const announced = readAnnouncedAgentUpdates()
    if (areAllIn(offered, announced)) return
    forgetDone()
    // eslint-disable-next-line react-hooks/set-state-in-effect -- what was announced is in the browser's storage, and another window may just have done it
    setOpenedOver(announced)
    setOpen(true)
  }, [forgetDone, mayOpen, offered])

  // Recorded only once they are really shown, whoever opened it.
  useEffect(() => {
    if (!open || offered.length === 0) return
    writeAnnouncedAgentUpdates({
      ...readAnnouncedAgentUpdates(),
      ...versionsOf(offered),
    })
  }, [offered, open])

  // It gave way before the user did anything about it: not announced yet.
  useEffect(() => {
    if (open || !openedOver) return
    writeAnnouncedAgentUpdates(openedOver)
    setWaiting(true)
    // eslint-disable-next-line react-hooks/set-state-in-effect -- goes with the record it has just put back
    setOpenedOver(null)
  }, [open, openedOver])

  if (!open && offered.length === 0 && underWay === 0) return null

  const speaks = !areAllIn(offered, putOff)
  const text =
    underWay > 0
      ? t("list.upgradingAllOf", { count: underWay })
      : offered.length > 0
        ? tBar("available", { count: offered.length })
        : t("toasts.upgradedAll", { count: updates.length })
  const label =
    underWay > 0 ? t("list.state.upgrading") : speaks ? text : null

  const onOpenChange = (next: boolean) => {
    if (next) forgetDone()
    setOpen(next)
    setOpenedOver(null)
  }
  const onLater = () => {
    const versions = { ...readPutOffAgentUpdates(), ...versionsOf(offered) }
    writePutOffAgentUpdates(versions)
    setPutOff(versions)
    onOpenChange(false)
  }
  const start = (agents: readonly AcpAgentInfo[], all: boolean) => {
    setOpenedOver(null)
    setAskedAll(all)
    upgrade(agents)
  }
  const startsAll = askedAll && (asking.length > 0 || underWay > 0)

  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger asChild>
        <button
          aria-label={label ? undefined : text}
          title={text}
          className={cn(
            "flex items-center gap-1.5 transition-colors",
            speaks && underWay === 0
              ? "text-primary hover:text-primary/80"
              : "hover:text-foreground"
          )}
        >
          {underWay > 0 ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : (
            <Bot aria-hidden className="size-3.5" />
          )}
          {label && <span className={STATUS_BAR_LABEL}>{label}</span>}
        </button>
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="end"
        className="w-80 gap-3 p-3"
        onOpenAutoFocus={(event) => {
          if (openedOver) event.preventDefault()
        }}
        onCloseAutoFocus={(event) => {
          // Unless the focus was in it: closing by itself it takes none away.
          if (document.activeElement !== document.body) event.preventDefault()
        }}
      >
        <div className="text-xs font-medium">{tBar("title")}</div>
        <ul
          aria-label={tBar("title")}
          className="-m-1 max-h-64 space-y-2 overflow-y-auto p-1"
        >
          {updates.map((update) => (
            <UpdateRow
              key={update.agent.agent_type}
              update={update}
              asked={!askedAll && asking.includes(update.agent.agent_type)}
              onUpgrade={() => start([update.agent], false)}
            />
          ))}
        </ul>
        <div className="flex items-center justify-end gap-2">
          {speaks ? (
            <Button size="sm" variant="ghost" onClick={onLater}>
              {tApp("remindLater")}
            </Button>
          ) : (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => onOpenChange(false)}
            >
              {tCommon("close")}
            </Button>
          )}
          {updates.length > 1 && (
            <Button
              size="sm"
              disabled={startsAll || offered.length === 0}
              aria-busy={startsAll || undefined}
              onClick={() =>
                start(
                  offered.map(({ agent }) => agent),
                  true
                )
              }
            >
              {startsAll ? (
                <Loader2 aria-hidden className="size-3.5 animate-spin" />
              ) : (
                <ArrowUpCircle aria-hidden className="size-3.5" />
              )}
              {t("list.upgradeAll")}
            </Button>
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}

/** One agent: the version there is and the newer one, or how far its upgrade
 *  is. Its button keeps its place through all of it. */
function UpdateRow({
  update: { agent, program, newer, state },
  asked,
  onUpgrade,
}: {
  update: AgentUpdate
  /** Its button was pressed, and that isn't answered yet. */
  asked: boolean
  onUpgrade: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const textOf = useProgramText()
  const { agent_type: agentType, installed_version: installed, name } = agent
  const progress =
    state === "queued"
      ? t("list.state.queued")
      : state === "running" && program
        ? textOf(program, newer)
        : null
  const versions = state === "offered" ? `${installed} → ${newer}` : newer
  const spins = asked || state === "running"
  const action = t("actions.upgrade")
  return (
    <li className="flex items-center gap-2.5">
      <AgentIcon agentType={agentType} className="size-5 shrink-0" />
      <div className="min-w-0 flex-1">
        <div className="truncate text-xs" title={name}>
          {name}
        </div>
        <div
          aria-live="polite"
          title={progress ?? versions ?? undefined}
          className="truncate text-2xs text-muted-foreground tabular-nums"
        >
          {progress ?? (
            <span dir="ltr" className="font-mono">
              {versions}
            </span>
          )}
        </div>
      </div>
      <div className="relative shrink-0">
        <Button
          type="button"
          size="xs"
          variant="outline"
          className={cn(state === "done" && "invisible")}
          disabled={state !== "offered" || asked}
          aria-busy={spins || undefined}
          aria-label={t("list.actionAria", { action, name })}
          onClick={onUpgrade}
        >
          {spins ? (
            <Loader2 aria-hidden className="animate-spin" />
          ) : (
            <ArrowUp aria-hidden />
          )}
          {action}
        </Button>
        {state === "done" && (
          <Check
            aria-hidden
            className="absolute inset-0 m-auto size-3.5 text-primary"
          />
        )}
      </div>
    </li>
  )
}
