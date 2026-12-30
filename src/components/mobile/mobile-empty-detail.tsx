"use client"

import { useTranslations } from "next-intl"

import { AgentGuide } from "@/components/agents/agent-guide"

import type { MobileTab } from "./mobile-location"
import { MOBILE_TAB_ICONS } from "./mobile-tab-bar"

const KEYS = {
  conversations: ["emptyConversations", "emptyConversationsHint"],
  assistant: ["emptyAssistant", "emptyAssistantHint"],
  settings: ["emptySettings", "emptySettingsHint"],
} as const

/**
 * Beside a tab's list with nothing picked from it yet. Nothing is opened for
 * the person — the first row opened by itself would be marked read. Beside
 * the conversations, with no agent ready, how to get one.
 */
export function MobileEmptyDetail({
  tab,
}: {
  tab: Exclude<MobileTab, "tasks">
}) {
  const t = useTranslations("Mobile.split")
  const Icon = MOBILE_TAB_ICONS[tab]
  const [title, hint] = KEYS[tab]
  return (
    <div className="h-full overflow-y-auto">
      <div className="flex min-h-full flex-col items-center justify-center gap-2 px-8 py-6 text-center">
        <span className="mb-1 flex size-14 items-center justify-center rounded-2xl bg-muted text-muted-foreground">
          <Icon className="size-7" />
        </span>
        <p className="text-[0.9375rem] font-semibold">{t(title)}</p>
        <p className="max-w-xs text-[0.8125rem] text-muted-foreground">
          {t(hint)}
        </p>
        {tab === "conversations" ? (
          <AgentGuide className="mt-4 text-start" />
        ) : null}
      </div>
    </div>
  )
}
