"use client"

/**
 * The extensions' status bar items (plan §8.2 "状态栏", deltas D53): on the
 * right, left of the built-in right-side items; at most 3 per extension (the
 * selector caps them); text, optional compactText, icon, tone and tooltip
 * (native `title`, as text only); a click opens the item's anchored popover
 * panel when `popover` is declared, or runs its `command`. Mounted in
 * `status-bar.tsx` in both layouts. Export name and props are final.
 *
 * Items keep to the built-in right-side items' rules: plain buttons, the
 * tooltip in `title`, `gap-4` apart (`gap-3` on a phone). On a phone, where
 * the built-in items are icons alone, an item with an icon shows just the
 * icon unless it supplies `compactText` (otherwise its text moves into the
 * tooltip and the accessible name) and one without keeps a shorter text.
 * Every item is placed on the right whatever its declared alignment: the bar
 * has one extension zone in this version.
 */

import { useMemo } from "react"
import { Puzzle } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import type {
  ExtensionContributions,
  PanelKey,
  StatusBarItem,
  StatusBarTone,
} from "@/lib/extensions/types.gen"
import { STATUS_BAR_LABEL } from "@/components/layout/status-bar-layout"
import { cn } from "@/lib/utils"
import {
  selectStatusBarItems,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { ExtensionIcon } from "./extension-icon"
import {
  ExtensionPanelShownProvider,
  useExtensionPanelContext,
} from "./panel-context"
import { ExtensionPanelHost } from "./panel-host"
import { runExtensionCommand } from "./run-command"
import { useEnabledExtensions, useExtensionName } from "./use-extension-ui"

export interface StatusBarExtensionsProps {
  /** The mobile status bar. */
  compact?: boolean
}

/** The items' text colour per tone; `neutral` keeps the bar's muted grey.
 *  The semantic tones are the app's `tone-*` colours. */
const TONE_CLASS: Record<StatusBarTone, string> = {
  neutral: "",
  attention: "text-primary",
  success: "text-tone-success",
  warning: "text-tone-warning",
  error: "text-tone-danger",
}

export function StatusBarExtensions({ compact }: StatusBarExtensionsProps) {
  // Gated on the switch (see `useEnabledExtensions`); the items as they are
  // now come from `statusBars`, which only status bar pushes move.
  const extensions = useEnabledExtensions()
  const statusBars = useExtensionsStore((state) => state.statusBars)
  const entries = useMemo(
    () => (extensions ? selectStatusBarItems(extensions, statusBars) : []),
    [extensions, statusBars]
  )
  if (entries.length === 0) return null
  return (
    <div
      data-extension-status-items=""
      className={cn("flex min-w-0 items-center", compact ? "gap-3" : "gap-4")}
    >
      {entries.map(({ extension, item }) => (
        <StatusBarExtensionItem
          key={`${extension.instance}:${item.id}`}
          extension={extension}
          item={item}
          compact={compact ?? false}
        />
      ))}
    </div>
  )
}

function StatusBarExtensionItem({
  extension,
  item,
  compact,
}: {
  extension: ExtensionContributions
  item: StatusBarItem
  compact: boolean
}) {
  const t = useTranslations("extensions.U3")
  const nameOf = useExtensionName()
  const name = nameOf(extension)
  const text = item.text.trim()
  const compactText = item.compactText?.trim() || ""
  const visibleText = compact && compactText ? compactText : text
  const tooltip = item.tooltip?.trim() || null
  const iconOnly = compact && !!item.icon && !compactText
  // With an icon, the text gives way when the status bar runs out of room,
  // as the built-in entries' words do (`STATUS_BAR_LABEL`); without one it
  // is all the item shows, so it stays.
  const collapsible = !!item.icon && !iconOnly
  // Extension text, shown as text: React escapes it, `title` never parses it.
  const title =
    [
      tooltip ??
        (iconOnly ||
        collapsible ||
        (compact && compactText && text !== compactText)
          ? text
          : null),
      name,
    ]
      .filter((part): part is string => !!part)
      .join("\n") || undefined
  const accessibleName =
    [text || compactText, tooltip]
      .filter((part): part is string => !!part)
      .join(" · ") || name

  const icon = item.icon ? (
    <ExtensionIcon
      icon={item.icon}
      extension={extension}
      fallback={Puzzle}
      className={iconOnly ? "size-3.5" : "h-3 w-3"}
    />
  ) : null
  const label =
    visibleText && !iconOnly ? (
      <span
        className={cn(
          "truncate",
          compact ? "max-w-16" : "max-w-40",
          collapsible && STATUS_BAR_LABEL
        )}
      >
        {visibleText}
      </span>
    ) : null
  const className = cn(
    "flex min-w-0 shrink items-center gap-1",
    TONE_CLASS[item.tone]
  )

  const popoverPanel = item.popover
    ? (extension.panels.find((p) => p.panel.id === item.popover) ?? null)
    : null

  if (popoverPanel) {
    return (
      <Popover>
        <PopoverTrigger asChild>
          <button
            type="button"
            data-extension-status-item={item.id}
            title={title}
            aria-label={accessibleName}
            className={cn(className, "transition-colors hover:text-foreground")}
          >
            {icon}
            {label}
            {iconOnly && text ? <span className="sr-only">{text}</span> : null}
          </button>
        </PopoverTrigger>
        <PopoverContent
          side="top"
          align="end"
          sideOffset={8}
          data-extension-status-popover={item.id}
          className="max-h-[min(70vh,520px)] w-80 overflow-y-auto p-3"
        >
          <StatusBarPopoverBody panelKey={popoverPanel.key} />
        </PopoverContent>
      </Popover>
    )
  }

  const command = item.command
  if (!command) {
    return (
      <span
        data-extension-status-item={item.id}
        title={title}
        className={className}
      >
        {icon}
        {label}
        {iconOnly && text ? <span className="sr-only">{text}</span> : null}
      </span>
    )
  }
  return (
    <button
      type="button"
      data-extension-status-item={item.id}
      title={title}
      aria-label={accessibleName}
      className={cn(className, "transition-colors hover:text-foreground")}
      onClick={() => {
        void runExtensionCommand(
          {
            instance: extension.instance,
            command: command.id,
            args: command.args,
          },
          t("commandFailed", { name })
        )
      }}
    >
      {icon}
      {label}
    </button>
  )
}

// Mounted only while the popover is open, so the window context hooks run
// only then. An open popover is on screen: the aux tabs' rule (`workspace`
// panels act while the aux tab of their key is the active one) is not the
// popover's, as with a sidebar view.
function StatusBarPopoverBody({ panelKey }: { panelKey: PanelKey }) {
  const context = useExtensionPanelContext()
  return (
    <ExtensionPanelShownProvider shown>
      <ExtensionPanelHost
        panelKey={panelKey}
        placement="workspace"
        context={context}
      />
    </ExtensionPanelShownProvider>
  )
}
