"use client"

import { useId, type ReactNode } from "react"
import { ChevronRight, CircleAlert, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { TintedSourceIcon } from "@/components/agents/source-picker"
import { SettingCard } from "@/components/shared/setting-card"
import { SortableItem, SortableList } from "@/components/shared/sortable-list"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import type { SourceFolder } from "@/lib/agent-contract"
import { keyIsOurs } from "@/lib/source-label"
import { useNow } from "@/lib/usage-limits/use-now"
import { cn } from "@/lib/utils"

import { StatusDot, useSourceLine } from "./source-status"
import type { AgentSourcesParts } from "./sources-parts"
import type { SourceItem } from "./source-view"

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
  const sortable = items.length > 1
  return (
    <SettingCard>
      {/* Over the names and the switches, so that these needn't each say what
          they are for. */}
      {items.some((item) => hasAutoUse(item, parts)) ? (
        <div
          aria-hidden
          className={cn(
            "flex h-8 items-center justify-between gap-3 pe-10 text-xs text-muted-foreground",
            sortable ? "ps-17" : "ps-10"
          )}
        >
          <span>{t("detail.name")}</span>
          <span className="truncate" title={t("row.autoUseHint")}>
            {t("row.autoUse")}
          </span>
        </div>
      ) : null}
      <SortableList
        order={items.map(({ source }) => source.id)}
        onReorder={order.preview}
        aria-label={t("title")}
        className="divide-y divide-border/60"
      >
        {items.map((item) => {
          const { id } = item.source
          const open = details === "inline" && selectedId === id
          return (
            <SortableItem
              key={id}
              id={id}
              data-source={id}
              handle={
                sortable
                  ? {
                      title: t("row.drag"),
                      label: t("row.dragOne", { name: item.name }),
                    }
                  : null
              }
              onDrop={order.commit}
              onMove={(step) => order.move(id, step)}
              className="data-held:bg-popover data-held:shadow-md"
            >
              {(handle) => (
                <>
                  <SourceListRow
                    item={item}
                    parts={parts}
                    handle={handle}
                    details={details}
                    open={open}
                    onOpen={() => select(open ? null : id)}
                  />
                  {open && parts.detail ? (
                    <div className="border-t border-border/60 bg-popover/60">
                      {parts.detail}
                    </div>
                  ) : null}
                </>
              )}
            </SortableItem>
          )
        })}
      </SortableList>
      <SigningInRows parts={parts} besideHandles={sortable} />
    </SettingCard>
  )
}

/** The logins on their way, below the sources: nothing is picked among them,
 *  and there is nothing about them to set. */
export function SigningInRows({
  parts,
  besideHandles = false,
}: {
  parts: AgentSourcesParts
  /** The rows above can be dragged: these begin where their icons do. */
  besideHandles?: boolean
}) {
  const t = useTranslations("SourceSettings.signingIn")
  const lines = parts.current?.signing_in ?? []
  return lines.map((one) => {
    const failed = one.phase === "failed"
    return (
      <div
        key={one.id}
        data-signing-in={one.id}
        className={cn(
          "flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-border/60 px-3 py-2.5 first:border-t-0",
          besideHandles && "ps-10"
        )}
      >
        <div className="flex min-w-0 flex-[1_1_9rem] items-center gap-3">
          {failed ? (
            <CircleAlert
              aria-hidden
              className="size-4 shrink-0 text-destructive"
            />
          ) : (
            <Loader2
              aria-hidden
              className="size-4 shrink-0 animate-spin text-muted-foreground"
            />
          )}
          <div className="min-w-0 flex-1">
            <p className="truncate text-sm font-medium">
              {one.name || t("name")}
            </p>
            <p role="status" className="text-xs text-muted-foreground">
              {t(failed ? "failed" : "goesOn")}
            </p>
          </div>
        </div>
        <div className="ms-auto flex shrink-0 items-center gap-2">
          <Button
            type="button"
            size="xs"
            variant="ghost"
            onClick={() => parts.actions.cancelSignIn(one)}
          >
            {t(failed ? "drop" : "cancel")}
          </Button>
          <Button
            type="button"
            size="xs"
            variant="outline"
            onClick={() => parts.actions.resumeSignIn(one.id)}
          >
            {t(failed ? "again" : "goOn")}
          </Button>
        </div>
      </div>
    )
  })
}

/**
 * One source: its name and what it is, how it stands and what is left of it;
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
  const tLabel = useTranslations("Sources.label")
  const line = useSourceLine()
  const now = useNow(60_000)
  const { source, name, sub, status } = item
  const text = (
    <>
      {/* What doesn't fit beside the name goes under it: the end of a key is
          what tells it from another one. */}
      <span className="flex min-w-0 flex-wrap items-center gap-x-1.5">
        <span className="max-w-full truncate text-sm font-medium">{name}</span>
        {sub ? (
          <span className="max-w-full truncate text-xs text-muted-foreground">
            {sub}
          </span>
        ) : null}
        {/* Its own name may say so already. */}
        {source.in_terminal && name !== tLabel("own") ? (
          <Badge variant="secondary" className="shrink-0">
            {t("inTerminal")}
          </Badge>
        ) : null}
      </span>
      <span
        className="mt-0.5 flex items-center gap-1.5 text-xs text-muted-foreground tabular-nums"
        aria-live="polite"
      >
        <StatusDot status={status} />
        <span className="truncate">{line(item, now)}</span>
      </span>
      {source.folder?.short ? <FolderLine folder={source.folder} /> : null}
    </>
  )
  return (
    <div
      className={cn(
        "relative flex flex-wrap items-center gap-x-3 gap-y-2 px-3 py-2.5",
        details !== null &&
          "transition-colors has-[[data-row-name]:hover]:bg-muted/60"
      )}
    >
      <div className="flex min-w-0 flex-[1_1_9rem] items-center gap-3">
        {handle}
        <TintedSourceIcon
          color={source.color}
          className="size-4 shrink-0 text-muted-foreground"
        />
        {details === null ? (
          <div className="min-w-0 flex-1">{text}</div>
        ) : (
          // The whole row is this button's (`after:inset-0`); what else can be
          // pressed stands above it.
          <button
            type="button"
            data-row-name
            aria-expanded={details === "inline" ? open : undefined}
            onClick={onOpen}
            className="min-w-0 flex-1 text-start outline-none after:absolute after:inset-0 after:cursor-pointer focus-visible:after:ring-2 focus-visible:after:ring-ring/50 focus-visible:after:ring-inset"
          >
            {text}
          </button>
        )}
      </div>
      <div className="ms-auto flex shrink-0 items-center gap-3">
        <RowAction item={item} parts={parts} />
        {hasAutoUse(item, parts) ? (
          <AutoUseSwitch item={item} parts={parts} named={details === null} />
        ) : null}
        {details === null ? null : (
          // Turned, it would lie over the row's button and take its clicks.
          <ChevronRight
            aria-hidden
            className={cn(
              "pointer-events-none size-4 shrink-0 text-muted-foreground transition-transform rtl:rotate-180",
              open && "rotate-90 rtl:rotate-90"
            )}
          />
        )}
      </div>
    </div>
  )
}

/** Where its files are. The last folder's name says the most, so a path without
 *  room for it all is cut before that. */
function FolderLine({ folder }: { folder: SourceFolder }) {
  const t = useTranslations("SourceSettings.row")
  const { path, place, short = "" } = folder
  const cut = Math.max(short.lastIndexOf("/"), short.lastIndexOf("\\"))
  return (
    <span
      className="mt-0.5 flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground/80"
      title={path}
    >
      <span className="flex min-w-0 font-mono text-[0.6875rem]" dir="ltr">
        <span className="min-w-0 truncate">
          {short.slice(0, Math.max(cut, 0))}
        </span>
        <span className="max-w-full shrink-0 truncate">
          {short.slice(Math.max(cut, 0))}
        </span>
      </span>
      {place === "default" ? (
        <span className="shrink-0">· {t("defaultFolder")}</span>
      ) : null}
    </span>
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
        className="relative z-10"
        disabled={disabled}
        onClick={() => actions.repair(source.id)}
      >
        {t("repair")}
      </Button>
    )
  }
  if (status.type === "key_refused" || status.type === "no_key") {
    const isOurs = keyIsOurs(source)
    return (
      <Button
        type="button"
        size="xs"
        variant={isOurs ? "default" : "outline"}
        className="relative z-10"
        disabled={disabled}
        onClick={() =>
          isOurs ? actions.changeKey(source.id) : actions.recheck(source.id)
        }
      >
        {t(isOurs ? "changeKey" : "recheck")}
      </Button>
    )
  }
  if (status.type === "signed_out") {
    return (
      <Button
        type="button"
        size="xs"
        className="relative z-10"
        disabled={disabled}
        onClick={() => actions.signIn(source.id)}
      >
        {t("signIn")}
      </Button>
    )
  }
  return null
}

/** Whether "Use automatically" is there to say: not with a single source,
 *  unless it is off there, which is then why a new conversation asks. */
function hasAutoUse(
  { source }: SourceItem,
  { items }: AgentSourcesParts
): boolean {
  if (source.enabled !== true) return false
  return items.length > 1 || source.auto_use !== true
}

function AutoUseSwitch({
  item,
  parts,
  named,
}: {
  item: SourceItem
  parts: AgentSourcesParts
  /** With its name beside it: there is no heading over it. */
  named: boolean
}) {
  const t = useTranslations("SourceSettings.row")
  const id = useId()
  const { source, name } = item
  return (
    <span
      className="relative z-10 flex items-center gap-1.5"
      title={t("autoUseHint")}
    >
      {named ? (
        <label
          htmlFor={id}
          className="cursor-pointer text-xs text-muted-foreground"
        >
          {t("autoUse")}
        </label>
      ) : null}
      <Switch
        id={id}
        checked={source.auto_use === true}
        aria-label={t("autoUseOne", { name })}
        disabled={parts.busy.has(source.id)}
        onCheckedChange={(next) => parts.actions.setAutoUse(item, next)}
      />
    </span>
  )
}
