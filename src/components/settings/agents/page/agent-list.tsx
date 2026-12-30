"use client"

import { useEffect, useMemo, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  ArrowUp,
  ChevronRight,
  Ellipsis,
  Loader2,
  type LucideIcon,
} from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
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
import { cn } from "@/lib/utils"

import { AgentContextMenu, AgentMenu, type AgentMenuItem } from "./agent-menu"
import {
  connectionAction,
  groupRows,
  isFirstInstall,
  programAction,
  type AgentRow,
  type AgentRowAction,
  type RowConnection,
} from "./agent-row"
import type { AgentTab } from "./agent-tabs"
import { useProblemText, useProgramText, useWhatIsLeft } from "./row-text"

export interface AgentListProps {
  /** In their order. */
  rows: readonly AgentRow[]
  /** The one whose settings are open. */
  selected: AgentType | null
  menuOf: (row: AgentRow) => AgentMenuItem[]
  /** The row was clicked, or the part of it that a tab is about. */
  onOpen: (agentType: AgentType, tab?: AgentTab) => void
  onAct: (row: AgentRow, action: AgentRowAction) => void
  onEnable: (row: AgentRow, enabled: boolean) => void
  /** The agents in use were put in this order. */
  onOrder: (order: AgentType[]) => void
}

// Columns once there is room for them. Before that the version is under the
// name, and the connection beside both, or under them where it is narrow. They
// line up with their headings and from row to row, so none of them takes its
// width from what is in it.
const COLUMNS =
  "grid grid-cols-[1.125rem_1.75rem_minmax(0,1fr)_4.5rem] items-center gap-x-3 px-3 @2xl:grid-cols-[1.125rem_1.75rem_minmax(0,1.1fr)_minmax(0,1fr)_minmax(0,1.2fr)_4.5rem]"

const typeOf = (row: AgentRow): AgentType => row.agent.agent_type

/**
 * The agents: the version each has here and what its new conversations run
 * on. What is wrong with either is said there, with the one thing to do about
 * it; an agent that is all right says nothing. Those in use are dragged into
 * their order; the others are folded away under them. One list for any width,
 * a phone's too.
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
            <span>{t("columns.version")}</span>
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

type RowProps = { row: AgentRow } & Pick<AgentListProps, "onOpen" | "onAct">

function Row({
  row,
  handle,
  selected,
  menuOf,
  onOpen,
  onAct,
  onEnable,
}: RowProps & {
  handle?: ReactNode
  selected: boolean
} & Pick<AgentListProps, "menuOf" | "onEnable">) {
  const t = useTranslations("AcpAgentSettings.list")
  const { agent, enabled } = row
  const { name, agent_type: agentType } = agent
  const items = menuOf(row)
  return (
    <AgentContextMenu items={items}>
      <div
        className={cn(
          COLUMNS,
          "relative min-h-14 py-2 transition-colors has-[[data-row-name]:hover]:bg-muted/40",
          selected && "bg-muted has-[[data-row-name]:hover]:bg-muted"
        )}
      >
        <span className="flex items-center">{handle}</span>
        <AgentIcon agentType={agentType} className="size-7" />
        <div className="flex min-w-0 flex-col gap-0.5 @lg:grid @lg:grid-cols-2 @lg:gap-x-3 @2xl:contents">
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
          <VersionCell row={row} onAct={onAct} />
          <ConnectionCell row={row} onAct={onAct} onOpen={onOpen} />
        </div>
        <div className="relative z-10 flex items-center justify-end gap-2 @2xl:col-start-6">
          {/* Also of one that isn't installed: new conversations offer it as
              long as it is on. */}
          <Switch
            checked={enabled}
            disabled={isFirstInstall(row)}
            onCheckedChange={(on) => onEnable(row, on)}
            aria-label={t("enable", { name })}
          />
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

/** Where a cell is, and from which width on it is a column of its own, with
 *  two lines. */
const CELLS = {
  version: {
    cell: "@2xl:col-start-4",
    lines: "@2xl:block @2xl:space-y-0.5",
    value: "@2xl:text-sm @2xl:text-foreground",
  },
  connection: {
    cell: "@lg:col-start-2 @lg:row-span-2 @lg:row-start-1 @2xl:col-start-5 @2xl:row-span-1 @2xl:row-start-1",
    lines: "@lg:block @lg:space-y-0.5",
    value: "@lg:text-sm @lg:text-foreground",
  },
} as const

/** What a row says under one heading: a value, and under it (beside it where
 *  it is no column) what there is to know about that; then the button for
 *  what has to be done. */
function Cell({
  of,
  value,
  note,
  button,
}: {
  of: keyof typeof CELLS
  value: ReactNode
  note?: ReactNode
  button?: ReactNode
}) {
  const at = CELLS[of]
  return (
    <div className={cn("flex min-w-0 items-center gap-2.5", at.cell)}>
      <div
        className={cn(
          "flex min-w-0 items-center gap-2 text-xs text-muted-foreground",
          at.lines
        )}
      >
        <div className={cn("flex min-w-0 items-center gap-1.5", at.value)}>
          {value}
        </div>
        {note ? (
          <div className="flex min-w-0 items-center gap-2">{note}</div>
        ) : null}
      </div>
      {button}
    </div>
  )
}

/** What a cell's action does, and to which agent. */
function useActionLabel(row: AgentRow) {
  const t = useTranslations("AcpAgentSettings.list")
  return (action: string) => t("actionAria", { action, name: row.agent.name })
}

/** The button for what has to be done before the agent can be used. */
function CellButton({
  row,
  action,
  onAct,
}: {
  row: AgentRow
  action: AgentRowAction
} & Pick<AgentListProps, "onAct">) {
  const t = useTranslations("AcpAgentSettings.list.action")
  const labelOf = useActionLabel(row)
  return (
    <Button
      type="button"
      size="xs"
      variant="outline"
      className="relative z-10 shrink-0"
      disabled={row.busy}
      aria-label={labelOf(t(action))}
      onClick={() => onAct(row, action)}
    >
      {t(action)}
    </Button>
  )
}

/** Something that can be done, in the line that says so. */
function CellLink({
  row,
  action,
  label,
  icon: Icon,
  onAct,
  disabled,
}: {
  row: AgentRow
  action: AgentRowAction
  label: string
  icon?: LucideIcon
  disabled?: boolean
} & Pick<AgentListProps, "onAct">) {
  const labelOf = useActionLabel(row)
  return (
    <Button
      type="button"
      size="xs"
      variant="link"
      // Its words start where the line does, under those above it: what lights
      // up is around them, and the icon behind them.
      className="relative z-10 -mx-1.5 -my-0.5 h-5 min-w-0 cursor-pointer border-0 px-1.5 font-normal after:absolute after:-inset-1 hover:bg-primary/10 hover:no-underline"
      disabled={disabled}
      aria-label={labelOf(label)}
      onClick={() => onAct(row, action)}
    >
      <span className="truncate">{label}</span>
      {Icon ? <Icon aria-hidden /> : null}
    </Button>
  )
}

/** That something is wrong, and what. */
function Trouble({ text, bad = false }: { text: string; bad?: boolean }) {
  return (
    <>
      <span
        aria-hidden
        className={cn(
          "size-2 shrink-0 rounded-full",
          bad ? "bg-destructive" : "bg-amber-500"
        )}
      />
      <span className="truncate" title={text}>
        {text}
      </span>
    </>
  )
}

function Spinner() {
  return (
    <Loader2
      aria-hidden
      className="size-3 shrink-0 animate-spin text-muted-foreground"
    />
  )
}

/** The version there is; that a newer one can be had, or what keeps it from
 *  starting. */
function VersionCell({ row, onAct }: Pick<RowProps, "row" | "onAct">) {
  const t = useTranslations("AcpAgentSettings.list")
  const textOf = useProgramText()
  const { busy, enabled, newer, program, queued } = row
  const action = programAction(row)
  // The last one that was there says nothing once it is gone.
  const version = program?.type === "not_installed" ? null : row.version
  const number = version ? (
    <span className="truncate tabular-nums" title={version}>
      {version}
    </span>
  ) : null
  if (program?.type === "installing" || program?.type === "removing") {
    const progress =
      program.type === "installing" ? program.install.progress : undefined
    const text = textOf(program, newer)
    const said = (
      <>
        <span className="truncate tabular-nums" title={text} aria-live="polite">
          {text}
        </span>
        <Spinner />
      </>
    )
    const stop = action ? (
      <CellLink
        row={row}
        action={action}
        label={t(`action.${action}`)}
        onAct={onAct}
      />
    ) : null
    // The version there is stays until there is another one.
    if (number) {
      return (
        <Cell
          of="version"
          value={number}
          note={
            <>
              <span className="flex min-w-0 items-center gap-1.5">{said}</span>
              {stop}
            </>
          }
        />
      )
    }
    return (
      <Cell
        of="version"
        value={said}
        note={
          progress !== undefined || stop ? (
            <>
              {progress !== undefined ? (
                // The words over it say how far it is.
                <Progress
                  value={progress}
                  aria-hidden
                  className="h-1 w-14 shrink-0"
                />
              ) : null}
              {stop}
            </>
          ) : null
        }
      />
    )
  }

  const wrong = program && program.type !== "checking" ? program : null
  const trouble =
    wrong === null ? null : wrong.type === "not_installed" ? (
      <span className="truncate text-muted-foreground">
        {textOf(wrong, newer)}
      </span>
    ) : (
      <Trouble text={textOf(wrong, newer)} bad={wrong.type === "broken"} />
    )
  const value = number ? (
    <>
      {number}
      {busy ? <Spinner /> : null}
    </>
  ) : trouble ? (
    trouble
  ) : busy || program ? (
    <>
      <Spinner />
      <span className="truncate">{t("state.checking")}</span>
    </>
  ) : (
    // Only a column has a place to fill.
    <span aria-hidden className="hidden @2xl:inline">
      —
    </span>
  )
  return (
    <Cell
      of="version"
      value={value}
      note={
        queued ? (
          <span className="truncate">{t("state.queued")}</span>
        ) : wrong ? (
          number && trouble
        ) : newer && enabled ? (
          <CellLink
            row={row}
            action="update"
            label={t("upgradeTo", { version: newer })}
            icon={ArrowUp}
            disabled={busy}
            onAct={onAct}
          />
        ) : null
      }
      button={
        wrong && action ? (
          <CellButton row={row} action={action} onAct={onAct} />
        ) : null
      }
    />
  )
}

/** Below this much left, the bar says so. */
const LITTLE_LEFT = 20

/** What new conversations run on: which one and what is left of it, or why
 *  there is nothing. It leads to the agent's connections. */
function ConnectionCell({ row, onAct, onOpen }: RowProps) {
  const t = useTranslations("AcpAgentSettings.list")
  const labelOf = useActionLabel(row)
  const textOf = useProblemText()
  const { agent, connection, problem } = row
  if (!connection && !problem) return null
  const action = connectionAction(problem)
  const trouble = problem ? <Trouble text={textOf(problem)} /> : null
  return (
    <Cell
      of="connection"
      value={
        connection ? (
          <>
            <button
              type="button"
              title={connection.name}
              aria-label={labelOf(connection.name)}
              onClick={() => onOpen(agent.agent_type, "sources")}
              className="relative z-10 min-w-0 cursor-pointer truncate rounded-sm text-start underline-offset-4 outline-none hover:underline focus-visible:ring-[3px] focus-visible:ring-ring/50"
            >
              {connection.name}
            </button>
            {connection.others > 0 ? (
              <span
                title={t("others", { count: connection.others })}
                className="shrink-0 rounded bg-muted px-1 text-2xs text-muted-foreground"
              >
                +{connection.others}
              </span>
            ) : null}
          </>
        ) : (
          trouble
        )
      }
      note={
        connection ? (trouble ?? <WhatIsLeft connection={connection} />) : null
      }
      button={
        action ? <CellButton row={row} action={action} onAct={onAct} /> : null
      }
    />
  )
}

function WhatIsLeft({ connection }: { connection: RowConnection }) {
  const text = useWhatIsLeft()(connection)
  const { left } = connection
  if (!text) return null
  return (
    <>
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
      <span className="truncate tabular-nums">{text}</span>
    </>
  )
}
