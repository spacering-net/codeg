"use client"

import type { ComponentType, ReactNode } from "react"
import {
  CircleUser,
  Inbox,
  ListChecks,
  MessagesSquare,
  Sparkles,
} from "lucide-react"
import { useTranslations } from "next-intl"

import { cn } from "@/lib/utils"

import { MOBILE_TABS, type MobileTab } from "./mobile-location"

const ICONS: Record<MobileTab, ComponentType<{ className?: string }>> = {
  inbox: Inbox,
  sessions: MessagesSquare,
  assistant: Sparkles,
  tasks: ListChecks,
  me: CircleUser,
}

/**
 * The five tabs along the bottom, above the home indicator's safe area.
 * `badges` puts a count (or a dot, for `true`) on a tab's icon.
 */
export function MobileTabBar({
  active,
  onSelect,
  badges,
}: {
  active: MobileTab
  onSelect: (tab: MobileTab) => void
  badges?: Partial<Record<MobileTab, number | boolean>>
}) {
  const t = useTranslations("Mobile")
  return (
    <nav
      aria-label={t("tabBar")}
      className="shrink-0 border-t border-border/60 bg-background/95 pb-[env(safe-area-inset-bottom)] backdrop-blur supports-[backdrop-filter]:bg-background/80"
    >
      <ul className="grid grid-cols-5">
        {MOBILE_TABS.map((tab) => {
          const Icon = ICONS[tab]
          const selected = tab === active
          return (
            <li key={tab}>
              <button
                type="button"
                onClick={() => onSelect(tab)}
                aria-current={selected ? "page" : undefined}
                className={cn(
                  "flex h-14 w-full flex-col items-center justify-center gap-0.5 text-[0.6875rem] font-medium",
                  selected ? "text-primary" : "text-muted-foreground"
                )}
              >
                <span className="relative">
                  <Icon className="size-[1.375rem]" />
                  <TabBadge value={badges?.[tab]} />
                </span>
                {t(`tabs.${tab}`)}
              </button>
            </li>
          )
        })}
      </ul>
    </nav>
  )
}

function TabBadge({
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
    <span className="absolute -end-2 -top-1 min-w-4 rounded-full bg-destructive px-1 text-center text-[0.625rem] leading-4 text-white ring-2 ring-background">
      {value > 99 ? "99+" : value}
    </span>
  )
}
