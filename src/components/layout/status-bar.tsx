"use client"

import { StatusBarAgentUpdates } from "@/components/layout/status-bar-agent-updates"
import { StatusBarStats } from "@/components/layout/status-bar-stats"
import { StatusBarTasks } from "@/components/layout/status-bar-tasks"
import { StatusBarAlerts } from "@/components/layout/status-bar-alerts"
import { StatusBarMcp } from "@/components/layout/status-bar-mcp"
import { StatusBarComputer } from "@/components/layout/status-bar-computer"
import { StatusBarUpdate } from "@/components/layout/status-bar-update"
import { StatusBarRemoteAccess } from "@/components/layout/status-bar-remote-access"
import { CommandDropdown } from "@/components/layout/command-dropdown"
import { StatusBarSrn } from "@/components/layout/status-bar-srn"
import { StatusBarExtensions } from "@/components/extensions/status-bar-items"
import {
  STATUS_BAR_ROOT,
  watchStatusBarFit,
} from "@/components/layout/status-bar-layout"
import { useIsMobile } from "@/hooks/use-mobile"
import { cn } from "@/lib/utils"

export function StatusBar() {
  const isMobile = useIsMobile()

  if (isMobile) {
    // Mobile mirrors the desktop bar: the SRN entry (whose menu also holds
    // the quick actions) and the workspace stats on the left, the command
    // launcher + alerts on the right. `h-8` (matching desktop) gives the h-6
    // command control room. The branch selector and context-window circle
    // live in the below-composer row, so those are the bar's only two
    // clusters. The SRN entry is its ring or avatar alone here: a name would
    // crowd the stats out.
    return (
      <div
        ref={watchStatusBarFit}
        className={cn(
          STATUS_BAR_ROOT,
          "h-8 shrink-0 border-t border-border ws-chrome-border ws-surface-muted px-3 flex items-center justify-between text-xs text-muted-foreground"
        )}
      >
        <div className="flex min-w-0 items-center gap-3">
          <StatusBarSrn compact />
          <StatusBarStats />
        </div>
        <div className="flex items-center gap-3">
          {/* Extensions' items lead the right cluster, so the built-in ones
              keep the edge. Nothing while extensions are off. */}
          <StatusBarExtensions compact />
          <StatusBarUpdate autoOpen />
          <StatusBarAgentUpdates />
          <CommandDropdown />
          {/* Narrow is a viewport width, not a browser: a desktop window
              shrunk below the breakpoint must still say whether remote
              access is up. Renders nothing where remote access is not this
              window's to manage (remote-desktop, inside the relay Shell). */}
          <StatusBarMcp />
          <StatusBarRemoteAccess />
          <StatusBarAlerts />
        </div>
      </div>
    )
  }

  return (
    // On the canvas under the islands: no fill and no top border of its own.
    <div
      // Short of room, the entries keep their icons and drop the words
      // after them (`STATUS_BAR_LABEL`).
      ref={watchStatusBarFit}
      className={cn(
        STATUS_BAR_ROOT,
        "h-8 shrink-0 ps-[calc(0.5rem+var(--island-gap))] pe-4 flex items-center justify-between text-xs text-muted-foreground"
      )}
    >
      {/* The branch selector, context-window circle and agent connection status
          moved to the below-composer folder/branch row; the left side now
          carries the SRN account entry (the window's bottom-left corner) —
          one menu for the account and the quick actions — then the
          workspace stats.

          Leading padding is `ps-2` (+ the canvas margin), not the symmetric `px-4` the trailing edge
          keeps (`pe-4`): it drops the SRN entry's glyph — the ring, or the
          avatar once signed in — onto the same vertical rail as the expanded
          sidebar's nav icons (New chat / Search / Automations / To-dos) and
          the folder / conversation icons below them, so the leading edge reads
          as one column top to bottom. Both are logical, so a right-to-left
          interface keeps the entry at its own leading edge, the right. The sidebar's rail axis is 0.375rem (nav
          container `px-1.5`) + 0.4375rem (row `pl-[0.4375rem]`) + half of its
          0.875rem icon = 1.25rem; the entry's glyph is centered in a 1.5rem
          (`h-6 w-6`) box, so its axis is 0.75rem in from the box's leading
          edge — hence 1.25 − 0.75 = 0.5rem here, plus the canvas margin
          (`--island-gap`) the workspace shell keeps at the window's edge
          before the sidebar starts. Matching the EDGES too (not
          just the axis) additionally requires the glyph to be the sidebar's
          0.875rem: the ring and the avatar are both `size-3.5`. Measured
          against the built stylesheet, the glyph occupies exactly 13–27px.
          Everything is rem-sized, so it stays locked under app zoom.

          The signed-in name follows the box, inside the same capsule. The
          quick actions used to have a launcher of their own beside it; they
          are now the rows of the entry's menu, so nothing else sits
          on the rail. */}
      <div className="flex min-w-0 items-center gap-3">
        <StatusBarSrn />
        <StatusBarStats />
      </div>
      <div className="flex items-center gap-4">
        {/* Extensions' items (plan deltas D53): left of the built-in right
            items, which keep the edge. Nothing while extensions are off. */}
        <StatusBarExtensions />
        <StatusBarUpdate autoOpen />
        <StatusBarAgentUpdates />
        <StatusBarTasks />
        {/* Command launcher (moved from the aux "session details" tab), taking
            the slot the old static branch label (StatusBarSessionInfo) held. */}
        <CommandDropdown />
        {/* Computer use: which windows agents may see right now. Renders
            nothing unless the desktop runtime has it switched on. */}
        <StatusBarComputer />
        {/* codeg-mcp service health. Opens a top-anchored popover from this
            corner. */}
        <StatusBarMcp />
        {/* Remote access: whether other devices can reach this Codeg right
            now (direct access, relays) and how many are using it. The
            desktop's own windows and codeg-server's direct-access browsers. */}
        <StatusBarRemoteAccess />
        <StatusBarAlerts />
      </div>
    </div>
  )
}
