"use client"

import { SquarePen } from "lucide-react"
import { useTranslations } from "next-intl"

import { cn } from "@/lib/utils"

import { MOBILE_TABS, type MobileTab } from "./mobile-location"
import {
  MOBILE_TAB_ICONS,
  MOBILE_TAB_ICON_SIZE,
  MobileTabBadge,
} from "./mobile-tab-bar"

/**
 * The tabs on a wide screen: a rail along the start edge — "new
 * conversation" on top, then the four tab roots, each its icon over its
 * name with the bar's badges. The same tabs, names and marks as the bar
 * along a phone's bottom (`MobileTabBar`).
 */
export function MobileTabRail({
  active,
  onSelect,
  onNew,
  badges,
}: {
  active: MobileTab
  onSelect: (tab: MobileTab) => void
  onNew: () => void
  badges?: Partial<Record<MobileTab, number | boolean>>
}) {
  const t = useTranslations("Mobile")
  return (
    <nav
      aria-label={t("tabBar")}
      className="flex w-20 shrink-0 flex-col items-center gap-3 border-e border-border/60 bg-muted/30 pt-3 pb-[max(env(safe-area-inset-bottom),0.75rem)]"
    >
      <button
        type="button"
        onClick={onNew}
        aria-label={t("newConversation")}
        className="flex size-12 shrink-0 items-center justify-center rounded-2xl bg-primary text-primary-foreground shadow-sm transition-transform hover:bg-primary/90 active:scale-[0.96]"
      >
        <SquarePen className="size-[1.375rem]" aria-hidden />
      </button>
      <ul className="flex w-full flex-col gap-1 px-1">
        {MOBILE_TABS.map((tab) => {
          const Icon = MOBILE_TAB_ICONS[tab]
          const selected = tab === active
          return (
            <li key={tab}>
              <button
                type="button"
                onClick={() => onSelect(tab)}
                aria-current={selected ? "page" : undefined}
                className={cn(
                  "flex w-full flex-col items-center gap-1 rounded-2xl py-2 text-[0.65625rem] transition-transform active:scale-[0.96]",
                  selected
                    ? "bg-foreground/[0.08] font-semibold text-foreground"
                    : "font-medium text-muted-foreground hover:bg-foreground/[0.04] hover:text-foreground"
                )}
              >
                <span className="relative">
                  <Icon className={MOBILE_TAB_ICON_SIZE[tab]} />
                  <MobileTabBadge value={badges?.[tab]} />
                </span>
                <span className="max-w-full truncate px-0.5">
                  {t(`tabs.${tab}`)}
                </span>
              </button>
            </li>
          )
        })}
      </ul>
    </nav>
  )
}
