"use client"

/**
 * One row of the extensions list (prototype ①②): icon, title, version,
 * source label ("from npm · not reviewed"), the one status
 * (`ExtensionStatus`), the runtime, high-impact marks, an update hint, and
 * the row's actions. Export name and props are final.
 */

import { useTranslations } from "next-intl"

import { Button, buttonVariants } from "@/components/ui/button"
import { DiscoverMark } from "@/components/harness/discover/discover-card"
import {
  HARNESS_ROW_CLASS,
  HARNESS_ROW_TILE_CLASS,
} from "@/components/harness/harness-styles"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionListItem,
  ExtensionStatus,
} from "@/lib/extensions/types.gen"
import { cn } from "@/lib/utils"
import {
  rowActionOf,
  useExtensionActions,
  type RowAction,
} from "./extension-actions"
import {
  ExtensionTile,
  SourceLabel,
  useExtensionLabels,
} from "./extension-parts"

export interface ExtensionRowProps {
  item: ExtensionListItem
  /** The row is the one the detail pane shows. */
  selected: boolean
  onSelect: () => void
}

/** How loud a status is: a problem the user can act on, or just "off". */
export function statusTone(
  status: ExtensionStatus
): "danger" | "warning" | "muted" | "normal" {
  switch (status.kind) {
    case "tampered":
    case "errored":
      return "danger"
    case "settingsNeedRepair":
    case "needsNode":
    case "needsNewerCodeg":
    case "unsupportedPlatform":
    case "suspended":
      return "warning"
    case "disabled":
    case "pausedForDevLink":
    case "pendingCleanup":
    case "stopping":
    case "switching":
      return "muted"
    case "active":
      return "normal"
    default:
      return "muted"
  }
}

export const STATUS_TONE_CLASS = {
  danger: "text-tone-danger",
  warning: "text-tone-warning",
  muted: "text-muted-foreground",
  normal: "text-muted-foreground",
} as const

/** The button that goes with a status (prototype ②). */
export function RowActionButton({
  item,
  action,
  className,
}: {
  item: ExtensionListItem
  action: RowAction
  className?: string
}) {
  const t = useTranslations("extensions.U1")
  const actions = useExtensionActions()
  const run = () => {
    switch (action) {
      case "confirmDev":
        actions.confirmDev(item)
        return
      case "repair":
        actions.settings(item)
        return
      case "restart":
        void actions.restart(item.instance)
        return
      case "reinstall":
        void actions.reinstall(item)
        return
      case "update":
        void actions.update(item)
        return
    }
  }
  return (
    <Button
      type="button"
      variant="outline"
      size="xs"
      className={cn("shrink-0 max-md:h-9", className)}
      onClick={run}
    >
      {t(`rowActions.${action}`)}
    </Button>
  )
}

export function ExtensionRow({ item, selected, onSelect }: ExtensionRowProps) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const labels = useExtensionLabels()
  const title = text(item.title) || item.instance
  const action = rowActionOf(item)
  const tone = statusTone(item.status)
  const update = item.update?.kind === "available" ? item.update : null
  const dev = item.dev ?? null

  // The second line: the status, or for a development link whose status is
  // fine, whether its folder is watched.
  let statusText = labels.status(item.status, item)
  if (dev && item.status.kind === "active") {
    statusText = dev.consentRequired
      ? t("dev.consentRequired")
      : dev.watching
        ? t("dev.watching")
        : statusText
  }

  return (
    // The action button sits inside the row's card, over its end: a button
    // cannot hold another, so the row keeps an invisible copy of it there
    // to make room.
    <li className="relative min-w-0" data-extension-instance={item.instance}>
      <button
        type="button"
        aria-current={selected}
        onClick={onSelect}
        className={HARNESS_ROW_CLASS}
      >
        <span className={HARNESS_ROW_TILE_CLASS}>
          <ExtensionTile
            icon={item.icon}
            instance={item.instance}
            className="size-4"
          />
        </span>
        <span className="min-w-0 flex-1 space-y-0.5">
          <span className="flex min-w-0 flex-wrap items-center gap-1.5">
            <span className="min-w-0 truncate text-sm font-medium">
              {title}
            </span>
            {dev && (
              <DiscoverMark size="sm" tone="info">
                {t("row.dev")}
              </DiscoverMark>
            )}
            {item.channel === "official" && item.approved === true && (
              <DiscoverMark size="sm" tone="success">
                {t("row.approved")}
              </DiscoverMark>
            )}
            {item.channel === "official" && item.approved === false && (
              <DiscoverMark size="sm" tone="warning">
                {t("source.notApproved")}
              </DiscoverMark>
            )}
            {item.status.kind === "active" && item.runtimeMode && (
              <DiscoverMark size="sm">
                {labels.mode(item.runtimeMode)}
              </DiscoverMark>
            )}
          </span>
          <span className="flex min-w-0 flex-wrap items-center gap-x-1.5 text-xs text-muted-foreground">
            {/* Approval is the mark beside the title. */}
            <SourceLabel source={item.source} className="truncate" />
            <span aria-hidden="true">·</span>
            <span className="tabular-nums">
              {t("row.version", { version: item.version })}
            </span>
            {update && (
              <DiscoverMark size="sm" tone="info">
                {update.version
                  ? t("row.updateTo", { version: update.version })
                  : t("row.updateAvailable")}
              </DiscoverMark>
            )}
          </span>
          <span
            className={cn(
              "block min-w-0 truncate text-xs",
              STATUS_TONE_CLASS[tone]
            )}
          >
            {statusText}
          </span>
          {item.highImpact.length > 0 && (
            // Spans, not the shared list: this is inside a button.
            <span className="flex min-w-0 flex-wrap gap-1 pt-0.5">
              {item.highImpact.map((ability) => (
                <DiscoverMark key={ability} size="sm" tone="warning">
                  {labels.highImpact(ability)}
                </DiscoverMark>
              ))}
            </span>
          )}
        </span>
        {action && (
          <span
            aria-hidden="true"
            className={cn(
              buttonVariants({ variant: "outline", size: "xs" }),
              "invisible shrink-0 max-md:h-9"
            )}
          >
            {t(`rowActions.${action}`)}
          </span>
        )}
      </button>
      {action && (
        <RowActionButton
          item={item}
          action={action}
          className="absolute end-3 top-1/2 -translate-y-1/2"
        />
      )}
    </li>
  )
}
