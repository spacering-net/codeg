"use client"

import { useTranslations } from "next-intl"
import { Direction } from "radix-ui"
import type { KeyboardEvent } from "react"

import {
  useUsageViewPrefs,
  type TokenUsageTab,
} from "@/lib/usage-limits/view-prefs"
import { cn } from "@/lib/utils"

const TABS: readonly TokenUsageTab[] = ["usage", "limits"]

export const tokenUsageTabId = (id: TokenUsageTab) => `token-usage-tab-${id}`
export const tokenUsagePanelId = (id: TokenUsageTab) =>
  `token-usage-panel-${id}`

/**
 * "Usage | Limits" in the window-chrome strip after the page's title, drawn
 * as the Harness page draws its sections (`HarnessSectionNav`): words, not
 * pills, the one on show underlined on the strip's bottom edge. The tab lives
 * in `useUsageViewPrefs`, which the page reads too.
 */
export function TokenUsageTabs() {
  const t = useTranslations("UsageLimits")
  const tab = useUsageViewPrefs((s) => s.tab)
  const setTab = useUsageViewPrefs((s) => s.setTab)
  const rtl = Direction.useDirection() === "rtl"

  const move = (event: KeyboardEvent<HTMLButtonElement>) => {
    const index = TABS.indexOf(tab)
    let next: number | null = null
    switch (event.key) {
      case "ArrowRight":
        next = index + (rtl ? -1 : 1)
        break
      case "ArrowLeft":
        next = index + (rtl ? 1 : -1)
        break
      case "Home":
        next = 0
        break
      case "End":
        next = TABS.length - 1
        break
    }
    if (next === null) return
    event.preventDefault()
    const target = TABS[(next + TABS.length) % TABS.length]
    setTab(target)
    document.getElementById(tokenUsageTabId(target))?.focus()
  }

  return (
    <div
      role="tablist"
      aria-label={t("tabsLabel")}
      aria-orientation="horizontal"
      className="no-scrollbar flex h-10 min-w-0 items-stretch overflow-x-auto"
    >
      {TABS.map((id) => {
        const selected = id === tab
        return (
          <button
            key={id}
            id={tokenUsageTabId(id)}
            type="button"
            role="tab"
            aria-selected={selected}
            aria-controls={tokenUsagePanelId(id)}
            tabIndex={selected ? 0 : -1}
            onClick={() => setTab(id)}
            onKeyDown={move}
            className={cn(
              "relative inline-flex h-10 shrink-0 items-center rounded-md px-2.5 text-[0.8125rem] font-medium whitespace-nowrap outline-none transition-colors",
              "focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
              "after:absolute after:inset-x-2.5 after:bottom-0 after:h-0.5 after:rounded-full after:transition-colors",
              selected
                ? "text-foreground after:bg-primary"
                : "text-muted-foreground after:bg-transparent hover:text-foreground"
            )}
          >
            {t(id === "usage" ? "tabUsage" : "tabLimits")}
          </button>
        )
      })}
    </div>
  )
}
