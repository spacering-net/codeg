"use client"

/**
 * One row of the extensions list: icon; the title over where it came from
 * and its version (with an update hint); the one status, as a badge. Its
 * actions are the detail's, and so is what it may do (the high-impact
 * marks): the list stays a list.
 */

import { useTranslations } from "next-intl"

import {
  ArrowRight,
  Code2,
  Loader2,
  ShieldAlert,
  ShieldCheck,
} from "lucide-react"

import { Button } from "@/components/ui/button"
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
import { useExtensionActions, type RowAction } from "./extension-actions"
import { ExtensionTile, useExtensionLabels } from "./extension-parts"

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
    // Waiting for settings the user has not filled in yet (or that a new
    // version reads differently): a step to take, not a fault.
    case "settingsNeedRepair":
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

/** The button that goes with a status, in the detail's status strip. */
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

type BadgeTone = "neutral" | "warning" | "danger" | "success" | "info"

/** The one badge a row ends with: its status, in a word or two. The full
 *  wording is the badge's title. */
export function useStatusBadge() {
  const t = useTranslations("extensions.U1")
  return (
    item: ExtensionListItem
  ): { tone: BadgeTone; text: string; live?: boolean; busy?: boolean } => {
    if (item.dev?.consentRequired) {
      return { tone: "warning", text: t("badge.needsConsent") }
    }
    const status = item.status
    switch (status.kind) {
      case "active": {
        if (!item.runsCode) return { tone: "success", text: t("badge.on") }
        switch (item.runtime.kind) {
          case "running":
            return { tone: "success", text: t("badge.running"), live: true }
          case "notRunning":
            return { tone: "neutral", text: t("badge.idle") }
          case "starting":
            return { tone: "info", text: t("badge.starting"), busy: true }
          case "restarting":
            return { tone: "warning", text: t("badge.restarting"), busy: true }
          case "stopping":
            return { tone: "neutral", text: t("badge.stopping"), busy: true }
          case "errored":
            return { tone: "danger", text: t("badge.errored") }
          case "needsNode":
            return { tone: "warning", text: t("badge.needsNode") }
          default:
            return { tone: "neutral", text: t("badge.unknown") }
        }
      }
      case "disabled":
        return { tone: "neutral", text: t("badge.disabled") }
      case "settingsNeedRepair":
        return { tone: "warning", text: t("badge.needsSettings") }
      case "errored":
        return { tone: "danger", text: t("badge.errored") }
      case "needsNode":
        return { tone: "warning", text: t("badge.needsNode") }
      case "tampered":
        return { tone: "danger", text: t("badge.tampered") }
      case "suspended":
        return { tone: "warning", text: t("badge.suspended") }
      case "needsNewerCodeg":
        return { tone: "warning", text: t("badge.needsNewerCodeg") }
      case "unsupportedPlatform":
        return { tone: "warning", text: t("badge.unsupported") }
      case "pausedForDevLink":
        return { tone: "neutral", text: t("badge.paused") }
      case "pendingCleanup":
        return { tone: "neutral", text: t("badge.cleaning"), busy: true }
      case "switching":
        return { tone: "info", text: t("badge.updating"), busy: true }
      case "stopping":
        return { tone: "neutral", text: t("badge.stopping"), busy: true }
      default:
        return { tone: "neutral", text: t("badge.unknown") }
    }
  }
}

/** A status badge: a dot while running, a spinner while it changes. */
export function StatusBadge({
  item,
  size = "sm",
}: {
  item: ExtensionListItem
  size?: "sm" | "md"
}) {
  const labels = useExtensionLabels()
  const badgeOf = useStatusBadge()
  const badge = badgeOf(item)
  return (
    <DiscoverMark tone={badge.tone} size={size}>
      {badge.busy ? (
        <Loader2 aria-hidden="true" className="animate-spin" />
      ) : badge.live ? (
        <span
          aria-hidden="true"
          className="size-1.5 shrink-0 rounded-full bg-current"
        />
      ) : null}
      <span title={labels.status(item.status, item)}>{badge.text}</span>
    </DiscoverMark>
  )
}

/** Where it came from, as a row's second line says it: the official
 *  catalog with its review shield, or the channel and "not reviewed". */
function RowSource({ item }: { item: ExtensionListItem }) {
  const t = useTranslations("extensions.U1")
  const labels = useExtensionLabels()
  if (item.dev) {
    return (
      <span className="flex min-w-0 items-center gap-1">
        <Code2 aria-hidden="true" className="size-3.5 shrink-0" />
        <span className="truncate">{t("row.devLink")}</span>
      </span>
    )
  }
  if (item.source.official) {
    const review = labels.review(item.source, item.approved)
    return (
      <span className="flex min-w-0 items-center gap-1">
        {item.approved === true ? (
          <span
            role="img"
            aria-label={review ?? undefined}
            title={review ?? undefined}
            className="inline-flex shrink-0 text-tone-success"
          >
            <ShieldCheck aria-hidden="true" className="size-3.5" />
          </span>
        ) : item.approved === false ? (
          <span
            role="img"
            aria-label={review ?? undefined}
            title={review ?? undefined}
            className="inline-flex shrink-0 text-tone-warning"
          >
            <ShieldAlert aria-hidden="true" className="size-3.5" />
          </span>
        ) : null}
        <span className="truncate">{t("source.official")}</span>
      </span>
    )
  }
  return (
    <span className="truncate">
      {t("row.notReviewed", { channel: labels.channel(item.source) })}
    </span>
  )
}

export function ExtensionRow({ item, selected, onSelect }: ExtensionRowProps) {
  const t = useTranslations("extensions.U1")
  const text = useExtensionText()
  const title = text(item.title) || item.instance
  const update = item.update?.kind === "available" ? item.update : null

  return (
    <li className="min-w-0" data-extension-instance={item.instance}>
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
        <span className="min-w-0 flex-1">
          <span className="block min-w-0 truncate text-sm font-medium">
            {title}
          </span>
          <span className="mt-0.5 flex min-w-0 items-center gap-1.5 text-xs whitespace-nowrap text-muted-foreground">
            <RowSource item={item} />
            <span aria-hidden="true">·</span>
            <span className="shrink-0 tabular-nums">
              {t("row.version", { version: item.version })}
            </span>
            {update && (
              <span
                title={
                  update.version
                    ? t("row.updateTo", { version: update.version })
                    : undefined
                }
                className="inline-flex shrink-0 items-center gap-0.5 font-medium text-tone-info tabular-nums"
              >
                {update.version ? (
                  <>
                    <ArrowRight
                      role="img"
                      aria-label={t("row.updateTo", {
                        version: update.version,
                      })}
                      className="size-3 rtl:rotate-180"
                    />
                    {update.version}
                  </>
                ) : (
                  t("row.updateAvailable")
                )}
              </span>
            )}
          </span>
        </span>
        <StatusBadge item={item} />
      </button>
    </li>
  )
}
