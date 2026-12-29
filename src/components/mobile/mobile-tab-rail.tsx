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
import type { SideStrip } from "./use-side-strip"

/** The outer display of an iPhone Duo held sideways: 466px high, where the
 *  inner one has 669px. The system keeps 82px of the strip for the camera. */
const FOLDED_SIDEWAYS = {
  room: "[@media(orientation:landscape)_and_(max-height:600px)]:max-h-[calc(100%-82px)]",
  aboveCamera:
    "[@media(orientation:landscape)_and_(max-height:600px)]:bottom-[82px] [@media(orientation:landscape)_and_(max-height:600px)]:pb-0",
}

/**
 * The tabs on a wide screen: a rail along the start edge — "new
 * conversation" on top, then the four tab roots, each its icon over its
 * name with the bar's badges. The same tabs, names and marks as the bar
 * along a phone's bottom (`MobileTabBar`).
 *
 * With `strip`, the rail stands in the strip a phone keeps for its status bar
 * down that side of the screen (`useSideStrip`) — in every layout, in place
 * of the bar. It rises from the bottom and stops below what the system draws
 * at the strip's top; where it does not fit (a large interface size), it
 * scrolls. Its foot needs no more than the screen's corner does: the home
 * indicator is in the middle of the screen, not under the strip. The outer
 * padding lines it up with the clock, which sits off the strip's middle.
 *
 * A folded iPhone Duo on its side (`FOLDED_SIDEWAYS`) has only the camera in
 * the strip, no status bar: at the top of a strip on the left, at the bottom
 * of one on the right, where the rail stands above it.
 */
export function MobileTabRail({
  active,
  onSelect,
  onNew,
  badges,
  strip = null,
}: {
  active: MobileTab
  onSelect: (tab: MobileTab) => void
  onNew: () => void
  badges?: Partial<Record<MobileTab, number | boolean>>
  strip?: SideStrip | null
}) {
  const t = useTranslations("Mobile")
  return (
    <nav
      aria-label={t("tabBar")}
      className={cn(
        "flex flex-col items-center select-none",
        strip
          ? cn(
              "absolute bottom-0 max-h-[calc(100%-174px)] gap-2 overflow-y-auto overscroll-contain pb-5 [scrollbar-width:none]",
              FOLDED_SIDEWAYS.room,
              strip === "right"
                ? cn(
                    "right-0 w-[var(--safe-right)] pr-3",
                    FOLDED_SIDEWAYS.aboveCamera
                  )
                : "left-0 w-[var(--safe-left)] pl-3"
            )
          : "w-20 shrink-0 gap-3 border-e border-border/60 bg-muted/30 pt-3 pb-[max(var(--safe-bottom),0.75rem)]"
      )}
    >
      <button
        type="button"
        onClick={onNew}
        aria-label={t("newConversation")}
        className={cn(
          "flex shrink-0 items-center justify-center rounded-2xl bg-primary text-primary-foreground shadow-sm transition-transform hover:bg-primary/90 active:scale-[0.96]",
          strip ? "size-11" : "size-12"
        )}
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
                  "flex w-full flex-col items-center rounded-2xl text-[0.65625rem] transition-transform active:scale-[0.96]",
                  strip ? "gap-0.5 py-1.5 leading-4" : "gap-1 py-2",
                  selected
                    ? "bg-foreground/[0.08] font-semibold text-foreground"
                    : "font-medium text-muted-foreground hover:bg-foreground/[0.04] hover:text-foreground"
                )}
              >
                <span className="relative">
                  <Icon className={MOBILE_TAB_ICON_SIZE} />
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
