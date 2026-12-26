"use client"

import {
  useCallback,
  useId,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
} from "react"
import { Reorder, useDragControls } from "motion/react"
import { ChevronDown, ChevronRight, GripVertical } from "lucide-react"
import { useTranslations } from "next-intl"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import { useNow } from "@/lib/usage-limits/use-now"
import { cn } from "@/lib/utils"

import { StatusDot, useSourceLine } from "./source-status"
import type { AgentSourcesParts } from "./sources-parts"
import { hasSignIn, type SourceItem } from "./source-view"

/** How a source's details are reached from its row: opened under it, or a
 *  level of their own (`null`: they are right below, on that level). */
export type RowDetails = "inline" | "elsewhere" | null

/** The sources in their order; with two or more they can be dragged. */
export function SourceList({
  parts,
  details,
}: {
  parts: AgentSourcesParts
  details: "inline" | "elsewhere"
}) {
  const t = useTranslations("SourceSettings")
  const { items, order, selectedId, select } = parts
  return (
    <Reorder.Group
      as="ul"
      axis="y"
      values={items.map(({ source }) => source.id)}
      onReorder={order.preview}
      aria-label={t("title")}
      className="space-y-2"
    >
      {items.map((item) => {
        const { id } = item.source
        const open = details === "inline" && selectedId === id
        return (
          <SourceListItem
            key={id}
            item={item}
            parts={parts}
            details={details}
            open={open}
            onOpen={() => select(open ? null : id)}
          />
        )
      })}
    </Reorder.Group>
  )
}

function SourceListItem({
  item,
  parts,
  details,
  open,
  onOpen,
}: {
  item: SourceItem
  parts: AgentSourcesParts
  details: "inline" | "elsewhere"
  open: boolean
  onOpen: () => void
}) {
  const t = useTranslations("SourceSettings.row")
  const dragControls = useDragControls()
  const { id } = item.source
  const { order } = parts
  const startDrag = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      event.preventDefault()
      dragControls.start(event)
    },
    [dragControls]
  )
  const moveByKey = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return
    event.preventDefault()
    order.move(id, event.key === "ArrowUp" ? -1 : 1)
  }
  const handle =
    parts.items.length > 1 ? (
      <button
        type="button"
        className="-ms-1 cursor-grab touch-none rounded p-0.5 text-muted-foreground outline-none hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring/50 active:cursor-grabbing pointer-coarse:p-2"
        title={t("drag")}
        aria-label={t("dragOne", { name: item.name })}
        onPointerDown={startDrag}
        onKeyDown={moveByKey}
      >
        <GripVertical aria-hidden className="size-3.5" />
      </button>
    ) : null
  return (
    <Reorder.Item
      as="li"
      value={id}
      data-source={id}
      drag="y"
      dragListener={false}
      dragControls={dragControls}
      dragMomentum={false}
      layout="position"
      onDragEnd={order.commit}
      className={cn(
        "relative overflow-hidden rounded-lg border bg-card",
        open && "border-primary/40"
      )}
    >
      <SourceListRow
        item={item}
        parts={parts}
        handle={handle}
        details={details}
        open={open}
        onOpen={onOpen}
      />
      {open && parts.detail ? (
        <div className="border-t bg-muted/20">{parts.detail}</div>
      ) : null}
    </Reorder.Item>
  )
}

/**
 * One source: how it stands, its name and what it is, what is left of it;
 * beside that the one thing to do about it, and "Use automatically".
 */
export function SourceListRow({
  item,
  parts,
  handle,
  details,
  open = false,
  onOpen,
}: {
  item: SourceItem
  parts: AgentSourcesParts
  handle?: ReactNode
  details: RowDetails
  open?: boolean
  onOpen?: () => void
}) {
  const t = useTranslations("SourceSettings.row")
  const line = useSourceLine()
  const now = useNow(60_000)
  const { source, name, sub, status } = item
  const text = (
    <>
      <StatusDot status={status} />
      <span className="min-w-0 flex-1">
        {/* What doesn't fit beside the name goes under it: the end of a key is
            what tells it from another one. */}
        <span className="flex min-w-0 flex-wrap items-center gap-x-1.5">
          <span className="max-w-full truncate text-sm font-medium">
            {name}
          </span>
          {sub ? (
            <span className="max-w-full truncate text-xs text-muted-foreground">
              {sub}
            </span>
          ) : null}
          {source.in_terminal ? (
            <Badge variant="secondary" className="shrink-0">
              {t("inTerminal")}
            </Badge>
          ) : null}
        </span>
        <span
          className="block truncate text-xs text-muted-foreground tabular-nums"
          aria-live="polite"
        >
          {line(item, now)}
        </span>
      </span>
    </>
  )
  return (
    <div className="flex flex-wrap items-center gap-x-2 gap-y-1 px-3 py-2">
      {source.color ? (
        <span
          aria-hidden
          className="absolute inset-y-0 start-0 w-1"
          style={{ backgroundColor: source.color }}
        />
      ) : null}
      <div className="flex min-w-0 flex-[1_1_14rem] items-center gap-2">
        {handle}
        {details === null ? (
          <div className="flex min-w-0 flex-1 items-center gap-2.5">{text}</div>
        ) : (
          <button
            type="button"
            aria-expanded={details === "inline" ? open : undefined}
            onClick={onOpen}
            className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 rounded-md text-start outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
          >
            {text}
            {details === "inline" ? (
              <ChevronDown
                aria-hidden
                className={cn(
                  "size-4 shrink-0 text-muted-foreground transition-transform",
                  open && "rotate-180"
                )}
              />
            ) : (
              <ChevronRight
                aria-hidden
                className="size-4 shrink-0 text-muted-foreground rtl:rotate-180"
              />
            )}
          </button>
        )}
      </div>
      <div className="ms-auto flex shrink-0 items-center gap-3">
        <RowAction item={item} parts={parts} />
        <AutoUseSwitch item={item} parts={parts} />
      </div>
    </div>
  )
}

/** The one thing that puts right what the row says is wrong. */
function RowAction({
  item,
  parts,
}: {
  item: SourceItem
  parts: AgentSourcesParts
}) {
  const t = useTranslations("SourceSettings.actions")
  const { source, status } = item
  const { actions, busy } = parts
  const disabled = busy.has(source.id)
  if (status.type === "needs_repair") {
    return (
      <Button
        type="button"
        size="xs"
        variant="outline"
        disabled={disabled}
        onClick={() => actions.repair(source.id)}
      >
        {t("repair")}
      </Button>
    )
  }
  if (!hasSignIn(source)) return null
  if (status.type === "signed_out") {
    return (
      <Button
        type="button"
        size="xs"
        disabled={disabled}
        onClick={() => actions.signIn(source.id)}
      >
        {t("signIn")}
      </Button>
    )
  }
  if (status.type === "unknown") {
    return (
      <Button
        type="button"
        size="xs"
        variant="outline"
        disabled={disabled}
        onClick={() => actions.recheck(source.id)}
      >
        {t("recheck")}
      </Button>
    )
  }
  return null
}

/** "Use automatically": nothing to say with one source, unless it is off
 *  there, which is then why a new conversation asks. */
function AutoUseSwitch({
  item,
  parts,
}: {
  item: SourceItem
  parts: AgentSourcesParts
}) {
  const t = useTranslations("SourceSettings.row")
  const id = useId()
  const { source, name } = item
  const on = source.auto_use === true
  if (source.enabled !== true) return null
  if (parts.items.length < 2 && on) return null
  return (
    <span className="flex items-center gap-1.5" title={t("autoUseHint")}>
      <label
        htmlFor={id}
        className="cursor-pointer text-xs text-muted-foreground"
      >
        {t("autoUse")}
      </label>
      <Switch
        id={id}
        checked={on}
        aria-label={t("autoUseOne", { name })}
        disabled={parts.busy.has(source.id)}
        onCheckedChange={(next) => parts.actions.setAutoUse(item, next)}
      />
    </span>
  )
}
