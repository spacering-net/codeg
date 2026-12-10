"use client"

import { ChartNoAxesColumn, MonitorCloud } from "lucide-react"
import { useTranslations } from "next-intl"
import { UsageLimitsStatusSummary } from "@/components/usage-limits/status-bar-summary"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useRemoteConnection } from "@/contexts/remote-connection-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { STATUS_BAR_CAPSULE } from "@/components/usage-limits/status-bar-summary"
import { useIsMac } from "@/hooks/use-is-mac"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { formatShortcutLabel } from "@/lib/keyboard-shortcuts"
import { cn } from "@/lib/utils"

/**
 * The workspace-stats cluster at the left end of the status bar.
 *
 * The conversation count doubles as the entry point to the Token Usage
 * dashboard — clicking it swaps the workbench route instead of
 * opening a popover, so the number is a door, not a dead end. The per-agent
 * breakdown the old popover held lives on that page in far richer form. The
 * limits summary beside it is the Subscription limits page's entry; both are capsules on
 * hover, as the SRN entry is.
 *
 * Both hover hints are native `title` attributes, not Radix tooltips: this is a
 * two-element status-bar cluster whose hints are one short line each, so the
 * floating-layer machinery bought nothing. Keeping both on the same mechanism
 * also avoids two different hover delays side by side.
 */
export function StatusBarStats() {
  const t = useTranslations("Folder.statusBar.stats")
  const stats = useAppWorkspaceStore((s) => s.stats)
  // Non-null only in a remote-desktop window (a Tauri client bound to a remote
  // codeg-server); local windows have no RemoteConnection in context.
  const remoteConnection = useRemoteConnection()?.connection ?? null
  const { routeId, setRoute } = useWorkbenchRoute()
  const { shortcuts } = useShortcutSettings()
  const isMac = useIsMac()
  const tokenUsageShortcut = shortcuts.open_token_usage
    ? formatShortcutLabel(shortcuts.open_token_usage, isMac)
    : ""
  const tokenUsageTitle = tokenUsageShortcut
    ? `${t("openUsage")} (${tokenUsageShortcut})`
    : t("openUsage")

  return (
    // Clipped across, not down: short of room the limits entry gives way
    // (it keeps what fits, then is cut), never the bar's other side; the
    // capsules' focus rings still show above and below.
    <div className="flex min-w-0 items-center gap-1 overflow-x-clip">
      {remoteConnection && (
        <span
          className="flex max-w-40 items-center gap-1.5 px-2"
          // Name on the first line, service URL on the second — the same two
          // lines the tooltip used to stack.
          title={`${remoteConnection.name}\n${remoteConnection.base_url}`}
        >
          <MonitorCloud className="h-3 w-3 shrink-0" />
          <span className="truncate">{remoteConnection.name}</span>
        </span>
      )}
      {stats && (
        <button
          type="button"
          onClick={() => setRoute("tokenUsage")}
          title={tokenUsageTitle}
          className={cn(
            STATUS_BAR_CAPSULE,
            "shrink-0",
            routeId === "tokenUsage" && "text-foreground"
          )}
        >
          <ChartNoAxesColumn className="h-3 w-3" />
          <span>
            {t("conversations", { count: stats.total_conversations })}
          </span>
        </button>
      )}
      <UsageLimitsStatusSummary />
    </div>
  )
}
