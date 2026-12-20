"use client"

import type { ComponentType, ReactNode } from "react"
import { Bot, ListTodo, MessagesSquare, SquarePen } from "lucide-react"
import { useTranslations } from "next-intl"

import { SrnRingIcon } from "@/components/srn-ring-icon"
import { cn } from "@/lib/utils"

import { MOBILE_TABS, type MobileTab } from "./mobile-location"

export const MOBILE_TAB_ICONS: Record<
  MobileTab,
  ComponentType<{ className?: string }>
> = {
  conversations: MessagesSquare,
  assistant: Bot,
  tasks: ListTodo,
  // The navigation tab, under the SpaceRing ring: the account, the
  // machines, the rest of the app.
  settings: SrnRingIcon,
}

/** Each icon's size: on a 1.4375rem square, as drawn. A lucide glyph keeps
 *  1/12 of its box clear on every side; the ring fills its own edge to edge,
 *  so it is drawn on the lucide glyph's 5/6 of the square, in its middle. */
export const MOBILE_TAB_ICON_SIZE: Record<MobileTab, string> = {
  conversations: "size-[1.4375rem]",
  assistant: "size-[1.4375rem]",
  tasks: "size-[1.4375rem]",
  settings: "m-[0.1171875rem] size-[1.203125rem]",
}

/** How far a tab root's list must keep its last row above the bar's top
 *  edge: the bar floats over the list, which scrolls on under it. */
export const MOBILE_TAB_BAR_INSET =
  "calc(3.875rem + max(env(safe-area-inset-bottom), 0.625rem) + 1rem)"

/** The frosted glass both pieces of the bar are made of. */
const MOBILE_TAB_GLASS =
  "pointer-events-auto bg-background/60 shadow-[0_8px_26px_rgba(0,0,0,0.12)] ring-1 ring-border/80 backdrop-blur-[14px] backdrop-saturate-[1.8] dark:bg-card/60"

/**
 * The tabs along the bottom: a floating capsule of the four tab roots, and
 * set apart from it a round "new conversation" button — which opens a
 * screen above the tab shown rather than being a tab of its own, so the
 * capsule keeps the tab it had. Nothing is painted behind them: the list
 * under them shows through the glass and the gap between the two.
 * `badges` puts a count (or a dot, for `true`) on a tab's icon.
 */
export function MobileTabBar({
  active,
  onSelect,
  onNew,
  badges,
  centered = false,
  iconsOnly = false,
}: {
  active: MobileTab
  onSelect: (tab: MobileTab) => void
  onNew: () => void
  badges?: Partial<Record<MobileTab, number | boolean>>
  /** Over a page as wide as the screen (a tablet's tasks): a phone's width
   *  of it, in the middle. */
  centered?: boolean
  /** At the foot of a list narrower than a phone (a tablet's list beside
   *  its screen), where the names would be cut: the icons, named for the
   *  screen reader and the pointer. */
  iconsOnly?: boolean
}) {
  const t = useTranslations("Mobile")
  return (
    <nav
      aria-label={t("tabBar")}
      className={cn(
        "pointer-events-none absolute inset-x-0 bottom-0 z-30 flex items-center gap-2.5 px-3.5 pb-[max(env(safe-area-inset-bottom),0.625rem)]",
        centered && "mx-auto max-w-[30rem]"
      )}
    >
      <ul
        className={cn(
          "grid h-[3.875rem] min-w-0 flex-1 grid-cols-4 rounded-[calc(var(--radius)*3.1)] p-1",
          MOBILE_TAB_GLASS
        )}
      >
        {MOBILE_TABS.map((tab) => {
          const Icon = MOBILE_TAB_ICONS[tab]
          const selected = tab === active
          return (
            <li key={tab} className="min-w-0">
              <button
                type="button"
                onClick={() => onSelect(tab)}
                aria-current={selected ? "page" : undefined}
                title={iconsOnly ? t(`tabs.${tab}`) : undefined}
                className={cn(
                  "flex h-full w-full flex-col items-center justify-center gap-px rounded-[calc(var(--radius)*2.7)] text-[0.65625rem] transition-transform active:scale-[0.96]",
                  selected
                    ? "bg-foreground/[0.08] font-semibold text-foreground"
                    : "font-medium text-muted-foreground"
                )}
              >
                <span className="relative">
                  <Icon className={MOBILE_TAB_ICON_SIZE[tab]} />
                  <MobileTabBadge value={badges?.[tab]} />
                </span>
                <span
                  className={iconsOnly ? "sr-only" : "max-w-full truncate px-1"}
                >
                  {t(`tabs.${tab}`)}
                </span>
              </button>
            </li>
          )
        })}
      </ul>
      <button
        type="button"
        onClick={onNew}
        aria-label={t("newConversation")}
        className={cn(
          "flex size-[3.875rem] shrink-0 items-center justify-center rounded-[calc(var(--radius)*3.1)] text-foreground transition-transform active:scale-[0.96]",
          MOBILE_TAB_GLASS
        )}
      >
        <SquarePen className="size-6" aria-hidden />
      </button>
    </nav>
  )
}

export function MobileTabBadge({
  value,
}: {
  value: number | boolean | undefined
}): ReactNode {
  if (value == null || value === false || value === 0) return null
  if (value === true) {
    return (
      <span
        aria-hidden
        className="absolute -end-0.5 -top-0.5 size-2 rounded-full bg-destructive ring-2 ring-background"
      />
    )
  }
  return (
    <span className="absolute -end-2.5 -top-1 min-w-4 rounded-4xl bg-destructive px-1 text-center text-[0.625rem] leading-4 font-semibold text-white ring-2 ring-background">
      {value > 99 ? "99+" : value}
    </span>
  )
}
