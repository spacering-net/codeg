"use client"

import { useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { useFormatter, useLocale, useTranslations } from "next-intl"
import { ChevronRight, Ellipsis, Loader2 } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { installProgressText } from "@/components/agents/readiness-row"
import { SortableItem, SortableList } from "@/components/shared/sortable-list"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { Progress } from "@/components/ui/progress"
import { Switch } from "@/components/ui/switch"
import { isCustomAgentType } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"
import { resetClock } from "@/lib/usage-limits/format"
import { useNow } from "@/lib/usage-limits/use-now"
import { cn } from "@/lib/utils"

import { AgentContextMenu, AgentMenu, type AgentMenuItem } from "./agent-menu"
import {
  groupRows,
  rowTone,
  type AgentRow,
  type AgentRowAction,
  type AgentRowState,
  type AgentRowTone,
  type RowConnection,
} from "./agent-row"

export interface AgentListProps {
  /** In their order. */
  rows: readonly AgentRow[]
  /** The one whose settings are open. */
  selected: AgentType | null
  menuOf: (row: AgentRow) => AgentMenuItem[]
  /** The row was clicked. */
  onOpen: (agentType: AgentType) => void
  onAct: (row: AgentRow, action: AgentRowAction) => void
  onEnable: (row: AgentRow, enabled: boolean) => void
  /** The agents in use were put in this order. */
  onOrder: (order: AgentType[]) => void
}

// Columns once there is room for them, two lines before that. They line up
// with their headings and from row to row, so none of them takes its width
// from what is in it; only an unusually long button makes the last one wider.
const COLUMNS =
  "grid grid-cols-[1.125rem_1.75rem_minmax(0,1fr)_auto] items-center gap-x-3 px-3 @2xl:grid-cols-[1.125rem_1.75rem_minmax(0,1fr)_minmax(0,1fr)_minmax(0,1.1fr)_minmax(10.5rem,auto)]"

const typeOf = (row: AgentRow): AgentType => row.agent.agent_type

/**
 * The agents: how each stands and what its new conversations run on, with
 * the one thing to do about it. Those in use are dragged into their order;
 * the others are folded away under them. One list for any width, a phone's
 * too.
 */
export function AgentList({
  rows,
  selected,
  onOrder,
  ...actions
}: AgentListProps) {
  const t = useTranslations("AcpAgentSettings.list")
  const tActions = useTranslations("AcpAgentSettings.actions")
  const { used, unused } = useMemo(() => groupRows(rows), [rows])

  // The order a drag has reached, until it is dropped.
  const [dragged, setDragged] = useState<AgentType[] | null>(null)
  const shown = useMemo(() => {
    if (!dragged) return used
    const place = new Map(dragged.map((type, index) => [type, index]))
    const placeOf = (row: AgentRow) => place.get(typeOf(row)) ?? dragged.length
    return [...used].sort((a, b) => placeOf(a) - placeOf(b))
  }, [dragged, used])
  const order = shown.map(typeOf)
  const drop = () => {
    if (dragged) onOrder(order)
    setDragged(null)
  }
  const move = (agentType: AgentType, step: 1 | -1) => {
    const from = order.indexOf(agentType)
    const to = from + step
    if (to < 0 || to >= order.length) return
    const next = [...order]
    next.splice(from, 1)
    next.splice(to, 0, agentType)
    onOrder(next)
  }

  const [unfolded, setUnfolded] = useState<boolean | null>(null)
  const open =
    unfolded ??
    (used.length === 0 || unused.some((row) => typeOf(row) === selected))

  const container = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!selected) return
    container.current
      ?.querySelector(`[data-agent-type="${selected}"]`)
      ?.scrollIntoView?.({ block: "nearest" })
  }, [selected])

  return (
    <div ref={container} className="@container space-y-3">
      {used.length > 0 ? (
        <div className="overflow-hidden rounded-xl border bg-card">
          <div
            aria-hidden
            className={cn(
              COLUMNS,
              "hidden h-8 border-b text-xs text-muted-foreground @2xl:grid"
            )}
          >
            <span className="col-start-3">{t("columns.agent")}</span>
            <span>{t("columns.state")}</span>
            <span>{t("columns.connection")}</span>
          </div>
          <SortableList
            order={order}
            onReorder={setDragged}
            aria-label={t("used")}
            className="divide-y"
          >
            {shown.map((row) => (
              <SortableItem
                key={typeOf(row)}
                id={typeOf(row)}
                data-agent-type={typeOf(row)}
                handle={
                  shown.length < 2
                    ? null
                    : {
                        title: tActions("dragSort"),
                        label: tActions("dragSortAgent", {
                          name: row.agent.name,
                        }),
                      }
                }
                onDrop={drop}
                onMove={(step) => move(typeOf(row), step)}
                className="data-held:bg-card data-held:shadow-md"
              >
                {(handle) => (
                  <Row
                    row={row}
                    handle={handle}
                    selected={typeOf(row) === selected}
                    {...actions}
                  />
                )}
              </SortableItem>
            ))}
          </SortableList>
        </div>
      ) : null}
      {unused.length > 0 ? (
        <Collapsible
          open={open}
          onOpenChange={setUnfolded}
          className="overflow-hidden rounded-xl border bg-card"
        >
          <CollapsibleTrigger className="flex h-10 w-full items-center gap-2 px-3 text-start text-xs text-muted-foreground outline-none hover:bg-muted/40 focus-visible:bg-muted/60">
            <ChevronRight
              aria-hidden
              className={cn(
                "size-4 shrink-0 transition-transform rtl:rotate-180",
                open && "rotate-90 rtl:rotate-90"
              )}
            />
            {t("unused", { count: unused.length })}
          </CollapsibleTrigger>
          <CollapsibleContent>
            <ul aria-label={t("unusedLabel")} className="divide-y border-t">
              {unused.map((row) => (
                <li key={typeOf(row)} data-agent-type={typeOf(row)}>
                  <Row
                    row={row}
                    selected={typeOf(row) === selected}
                    {...actions}
                  />
                </li>
              ))}
            </ul>
          </CollapsibleContent>
        </Collapsible>
      ) : null}
    </div>
  )
}

function Row({
  row,
  handle,
  selected,
  menuOf,
  onOpen,
  onAct,
  onEnable,
}: {
  row: AgentRow
  handle?: ReactNode
  selected: boolean
} & Pick<AgentListProps, "menuOf" | "onOpen" | "onAct" | "onEnable">) {
  const t = useTranslations("AcpAgentSettings.list")
  const { agent, action, running, version, newer, state } = row
  const { name, agent_type: agentType } = agent
  const items = menuOf(row)
  // What there is to know of its version, under its name.
  const versions = [version, newer && t("newer", { version: newer })].filter(
    Boolean
  )
  return (
    <AgentContextMenu items={items}>
      <div
        data-state-type={state.type}
        className={cn(
          COLUMNS,
          "relative min-h-14 py-2 transition-colors has-[[data-row-name]:hover]:bg-muted/40",
          selected && "bg-muted has-[[data-row-name]:hover]:bg-muted"
        )}
      >
        <span className="flex items-center">{handle}</span>
        <AgentIcon agentType={agentType} className="size-7" />
        <div className="col-start-3 min-w-0 space-y-0.5">
          <div className="flex min-w-0 items-center gap-1.5">
            {/* The whole row is this button's (`after:inset-0`); what else
                can be pressed stands above it. */}
            <button
              type="button"
              data-row-name
              aria-expanded={selected}
              onClick={() => onOpen(agentType)}
              className="min-w-0 truncate text-start text-sm font-medium outline-none after:absolute after:inset-0 after:cursor-pointer focus-visible:after:ring-2 focus-visible:after:ring-ring/50 focus-visible:after:ring-inset"
            >
              {name}
            </button>
            {isCustomAgentType(agentType) ? (
              <Badge variant="outline" className="shrink-0">
                {t("custom")}
              </Badge>
            ) : null}
          </div>
          {versions.length > 0 ? (
            <p className="hidden truncate text-xs text-muted-foreground tabular-nums @2xl:block">
              {versions.join(" · ")}
            </p>
          ) : null}
          {/* Without columns the second line says how it stands. */}
          <div className="flex min-w-0 items-center gap-1.5 overflow-hidden text-xs text-muted-foreground @2xl:hidden">
            <StateText
              state={state}
              busy={row.busy}
              className="max-w-full shrink-0"
            />
            <ConnectionLine connection={row.connection} />
          </div>
        </div>
        <div className="hidden min-w-0 space-y-0.5 @2xl:block">
          <StateCell state={state} busy={row.busy} />
          {running > 0 ? (
            <p className="truncate ps-5 text-xs text-muted-foreground">
              {t("running", { count: running })}
            </p>
          ) : null}
        </div>
        <div className="hidden min-w-0 @2xl:block">
          <ConnectionCell connection={row.connection} />
        </div>
        <div className="relative z-10 flex items-center justify-end gap-2">
          {action ? (
            <Button
              type="button"
              size="xs"
              variant={
                action === "update" || action === "cancel_install"
                  ? "outline"
                  : "default"
              }
              disabled={row.busy && action !== "cancel_install"}
              aria-label={t("actionAria", {
                action: t(`action.${action}`),
                name,
              })}
              onClick={() => onAct(row, action)}
            >
              {t(`action.${action}`)}
            </Button>
          ) : null}
          {state.type === "not_installed" ? null : (
            <Switch
              checked={row.enabled}
              onCheckedChange={(enabled) => onEnable(row, enabled)}
              aria-label={t("enable", { name })}
            />
          )}
          <AgentMenu items={items}>
            <Button
              type="button"
              size="icon-sm"
              variant="ghost"
              aria-label={t("more", { name })}
            >
              <Ellipsis aria-hidden />
            </Button>
          </AgentMenu>
        </div>
      </div>
    </AgentContextMenu>
  )
}

const DOT: Record<Exclude<AgentRowTone, "busy">, string> = {
  good: "bg-emerald-500",
  warn: "bg-amber-500",
  bad: "bg-destructive",
  muted: "bg-muted-foreground/40",
}

/** An agent's state in words. */
function useStateText(): (state: AgentRowState) => string {
  const t = useTranslations("AcpAgentSettings.list.state")
  const tStatus = useTranslations("Sources.status")
  const tReadiness = useTranslations("AgentReadiness")
  const format = useFormatter()
  const locale = useLocale()
  const now = useNow(60_000)
  return (state) => {
    switch (state.type) {
      case "installing":
        return installProgressText(tReadiness, format, state.install)
      case "broken":
        return t(state.why)
      case "used_up":
        return state.until
          ? t("used_up_until", {
              time: resetClock(Date.parse(state.until), now, locale),
            })
          : t("used_up")
      case "no_address":
        return tStatus("no_address")
      default:
        return t(state.type)
    }
  }
}

/** An agent's state: a dot, or that something is going on, and the words. */
export function StateText({
  state,
  busy,
  className,
}: {
  state: AgentRowState
  busy: boolean
  className?: string
}) {
  const text = useStateText()(state)
  const tone = rowTone(state)
  return (
    <span className={cn("flex min-w-0 items-center gap-2", className)}>
      {busy || tone === "busy" ? (
        <Loader2
          aria-hidden
          className="size-3 shrink-0 animate-spin text-muted-foreground"
        />
      ) : (
        <span
          aria-hidden
          data-tone={tone}
          className={cn("mx-0.5 size-2 shrink-0 rounded-full", DOT[tone])}
        />
      )}
      <span className="truncate" title={text}>
        {text}
      </span>
    </span>
  )
}

function StateCell({ state, busy }: { state: AgentRowState; busy: boolean }) {
  const progress = state.type === "installing" ? state.install.progress : null
  return (
    <div aria-live="polite">
      <StateText state={state} busy={busy} className="text-sm" />
      {progress != null ? (
        // The words beside it say how far it is.
        <Progress value={progress} aria-hidden className="mt-1 h-1 max-w-40" />
      ) : null}
    </div>
  )
}

/** What is left of a connection, or that it is paid by use; `null`: nothing
 *  is known. */
function useWhatIsLeft(): (connection: RowConnection) => string | null {
  const t = useTranslations("AcpAgentSettings.list")
  return ({ left, metered }) =>
    left !== null ? t("left", { percent: left }) : metered ? t("metered") : null
}

/** A connection behind the state, on the line they share. */
function ConnectionLine({ connection }: { connection: RowConnection | null }) {
  const rest = useWhatIsLeft()
  if (!connection) return null
  const text = [connection.name, rest(connection)].filter(Boolean).join(" · ")
  return (
    <>
      <span aria-hidden>·</span>
      <span className="truncate tabular-nums" title={text}>
        {text}
      </span>
    </>
  )
}

/** Below this much left, the bar says so. */
const LITTLE_LEFT = 20

function ConnectionCell({ connection }: { connection: RowConnection | null }) {
  const t = useTranslations("AcpAgentSettings.list")
  const rest = useWhatIsLeft()
  if (!connection) return null
  const { name, left, others } = connection
  const text = rest(connection)
  return (
    <div className="space-y-0.5">
      <div className="flex min-w-0 items-center gap-1.5 text-sm">
        <span className="truncate" title={name}>
          {name}
        </span>
        {others > 0 ? (
          <span
            title={t("others", { count: others })}
            className="shrink-0 rounded bg-muted px-1 text-2xs text-muted-foreground"
          >
            +{others}
          </span>
        ) : null}
      </div>
      {text ? (
        <div className="flex items-center gap-2 text-xs text-muted-foreground tabular-nums">
          {left !== null ? (
            <span
              aria-hidden
              className="h-1 w-14 shrink-0 overflow-hidden rounded-full bg-muted-foreground/20"
            >
              <span
                className={cn(
                  "block h-full rounded-full",
                  left < LITTLE_LEFT ? "bg-amber-500" : "bg-emerald-500"
                )}
                style={{ width: `${left}%` }}
              />
            </span>
          ) : null}
          <span className="truncate">{text}</span>
        </div>
      ) : null}
    </div>
  )
}
