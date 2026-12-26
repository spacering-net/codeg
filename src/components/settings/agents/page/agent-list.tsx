"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
} from "react"
import { Reorder, useDragControls } from "motion/react"
import { useFormatter, useLocale, useTranslations } from "next-intl"
import { ChevronRight, Ellipsis, GripVertical, Loader2 } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { installProgressText } from "@/components/agents/readiness-row"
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
  /** Its settings stand beside the list: where that leaves it little room,
   *  a row keeps its name and its state. */
  squeezed?: boolean
  menuOf: (row: AgentRow) => AgentMenuItem[]
  /** The row was clicked. */
  onOpen: (agentType: AgentType) => void
  onAct: (row: AgentRow, action: AgentRowAction) => void
  onEnable: (row: AgentRow, enabled: boolean) => void
  /** The agents in use were put in this order. */
  onOrder: (order: AgentType[]) => void
}

// The columns line up with their headings, so none of them takes its width
// from what is in it.
const COLUMNS =
  "grid grid-cols-[1.125rem_1.625rem_minmax(0,1fr)_auto] items-center gap-x-3 px-3 @3xl:grid-cols-[1.125rem_1.625rem_minmax(0,1.1fr)_minmax(0,1.1fr)_minmax(0,1.3fr)_5.5rem_11rem]"

const typeOf = (row: AgentRow): AgentType => row.agent.agent_type

/**
 * The agents: how each stands and what its new conversations run on, with
 * the one thing to do about it. Those in use are dragged into their order;
 * the others are folded away under them. One list for a wide page, for the
 * strip beside the open settings and for a phone.
 */
export function AgentList({
  rows,
  selected,
  squeezed = false,
  onOrder,
  ...actions
}: AgentListProps) {
  const t = useTranslations("AcpAgentSettings.list")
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
              "hidden h-9 border-b text-xs text-muted-foreground @3xl:grid"
            )}
          >
            <span className="col-start-3">{t("columns.agent")}</span>
            <span>{t("columns.state")}</span>
            <span>{t("columns.connection")}</span>
            <span>{t("columns.version")}</span>
          </div>
          <Reorder.Group
            as="ul"
            axis="y"
            values={order}
            onReorder={setDragged}
            aria-label={t("used")}
            className="divide-y"
          >
            {shown.map((row) => (
              <SortableRow
                key={typeOf(row)}
                row={row}
                alone={shown.length < 2}
                onDrop={drop}
                onMove={(step) => move(typeOf(row), step)}
              >
                {(handle) => (
                  <Row
                    row={row}
                    handle={handle}
                    selected={typeOf(row) === selected}
                    squeezed={squeezed}
                    {...actions}
                  />
                )}
              </SortableRow>
            ))}
          </Reorder.Group>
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
                    squeezed={squeezed}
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

function SortableRow({
  row,
  alone,
  onDrop,
  onMove,
  children,
}: {
  row: AgentRow
  /** There is nothing to sort it among. */
  alone: boolean
  onDrop: () => void
  onMove: (step: 1 | -1) => void
  children: (handle: ReactNode) => ReactNode
}) {
  const t = useTranslations("AcpAgentSettings.actions")
  const controls = useDragControls()
  const start = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      event.preventDefault()
      controls.start(event)
    },
    [controls]
  )
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return
    event.preventDefault()
    onMove(event.key === "ArrowUp" ? -1 : 1)
  }
  return (
    <Reorder.Item
      as="li"
      value={typeOf(row)}
      data-agent-type={typeOf(row)}
      dragListener={false}
      dragControls={controls}
      dragMomentum={false}
      layout="position"
      onDragEnd={onDrop}
      className="relative bg-card"
    >
      {children(
        alone ? null : (
          <button
            type="button"
            title={t("dragSort")}
            aria-label={t("dragSortAgent", { name: row.agent.name })}
            onPointerDown={start}
            onKeyDown={onKeyDown}
            className="relative z-10 -mx-1 inline-flex h-7 w-6 cursor-grab touch-none items-center justify-center rounded text-muted-foreground/60 outline-none after:absolute after:-inset-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 active:cursor-grabbing"
          >
            <GripVertical className="size-4" aria-hidden />
          </button>
        )
      )}
    </Reorder.Item>
  )
}

function Row({
  row,
  handle,
  selected,
  squeezed,
  menuOf,
  onOpen,
  onAct,
  onEnable,
}: {
  row: AgentRow
  handle?: ReactNode
  selected: boolean
  squeezed: boolean
} & Pick<AgentListProps, "menuOf" | "onOpen" | "onAct" | "onEnable">) {
  const t = useTranslations("AcpAgentSettings.list")
  const { agent, action, running, version, newer, state } = row
  const { name, agent_type: agentType } = agent
  const items = menuOf(row)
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
        <span className="row-span-3 row-start-1 flex items-center @3xl:row-span-1">
          {handle}
        </span>
        <AgentIcon
          agentType={agentType}
          className="row-span-3 row-start-1 size-6 @3xl:row-span-1"
        />
        <div className="col-start-3 row-start-1 min-w-0">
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
          {running > 0 ? (
            <p className="hidden truncate text-xs text-muted-foreground @3xl:block">
              {t("running", { count: running })}
            </p>
          ) : null}
        </div>
        <div className="col-start-3 row-start-2 min-w-0 @3xl:col-start-4 @3xl:row-start-1">
          <StateCell state={state} busy={row.busy} />
        </div>
        <div className="col-start-3 row-start-3 min-w-0 @3xl:col-start-5 @3xl:row-start-1">
          <ConnectionCell connection={row.connection} />
        </div>
        <div className="hidden min-w-0 text-xs @3xl:col-start-6 @3xl:row-start-1 @3xl:block">
          <p className="truncate tabular-nums">{version ?? "—"}</p>
          {newer ? (
            <p className="truncate text-muted-foreground">
              {t("newer", { version: newer })}
            </p>
          ) : null}
        </div>
        <div
          className={cn(
            "relative z-10 col-start-4 row-span-3 row-start-1 flex items-center justify-end gap-2 @3xl:col-start-7 @3xl:row-span-1",
            squeezed && "@max-md:hidden"
          )}
        >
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
          {state.type === "not_installed" ? null : (
            <Switch
              checked={row.enabled}
              onCheckedChange={(enabled) => onEnable(row, enabled)}
              aria-label={t("enable", { name })}
            />
          )}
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
      <StateText
        state={state}
        busy={busy}
        className="text-xs text-muted-foreground @3xl:text-sm @3xl:text-foreground"
      />
      {progress != null ? (
        // The words beside it say how far it is.
        <Progress value={progress} aria-hidden className="mt-1 h-1 max-w-40" />
      ) : null}
    </div>
  )
}

/** Below this much left, the bar says so. */
const LITTLE_LEFT = 20

function ConnectionCell({ connection }: { connection: RowConnection | null }) {
  const t = useTranslations("AcpAgentSettings.list")
  if (!connection) {
    return <p className="hidden text-sm text-muted-foreground @3xl:block">—</p>
  }
  const { name, left, metered, others } = connection
  const rest =
    left !== null ? t("left", { percent: left }) : metered ? t("metered") : null
  return (
    // One line where the row is narrow, two in its own column.
    <div className="flex min-w-0 items-center gap-x-1.5 text-xs text-muted-foreground @3xl:block">
      <div className="flex min-w-0 items-center gap-1.5 @3xl:text-sm @3xl:text-foreground">
        <span className="truncate" title={name}>
          {name}
        </span>
        {others > 0 ? (
          <span
            title={t("others", { count: others })}
            className="shrink-0 rounded border px-1 text-2xs text-muted-foreground"
          >
            +{others}
          </span>
        ) : null}
      </div>
      {rest ? (
        <div className="flex shrink-0 items-center gap-2">
          <span aria-hidden className="@3xl:hidden">
            ·
          </span>
          <span className="tabular-nums">{rest}</span>
          {left !== null ? (
            <span
              aria-hidden
              className="hidden h-1 w-16 overflow-hidden rounded-full bg-muted-foreground/20 @3xl:block"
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
        </div>
      ) : null}
    </div>
  )
}
