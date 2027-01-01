"use client"

import { useId } from "react"
import { Files } from "lucide-react"
import { useTranslations } from "next-intl"

import { Switch } from "@/components/ui/switch"
import type { StopOffer, SwitchOption } from "@/lib/agent-contract"
import { formatTokenCount } from "@/lib/token-format"
import { cn } from "@/lib/utils"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

import { menuRow } from "./source-options"

/** How much of its context window the conversation takes, in tokens, as the
 *  composer shows it; `null` when nothing says. */
function useTokensInContext(conversationId: number): number | null {
  return useConversationRuntimeStore(({ byConversationId }) => {
    // Under its own id, or the one its tab opened with as a draft.
    const shown =
      byConversationId.get(conversationId) ??
      [...byConversationId.values()].find(
        (session) => session.dbConversationId === conversationId
      )
    const live = shown?.transcript?.session.context_usage?.used
    // Nothing used is nothing said.
    return live || shown?.sessionStats?.context_window_used_tokens || null
  })
}

/** What keeping the whole conversation does, and what it costs. */
export function useKeepAllHint(conversationId: number): string {
  const t = useTranslations("SourceMenu.keepAll")
  const tokens = useTokensInContext(conversationId)
  return tokens === null
    ? t("hint")
    : t("hintTokens", { tokens: formatTokenCount(tokens) })
}

/** Whether one of `options` could go on with the whole conversation, though it
 *  keeps its sessions in another folder. */
export function canKeepAll(
  options: readonly Pick<SwitchOption | StopOffer, "can_keep_all">[]
): boolean {
  return options.some((option) => option.can_keep_all)
}

/** "Keep the whole conversation", for whichever source is picked next. */
export function KeepAll({
  conversationId,
  checked,
  onChange,
  phone,
}: {
  conversationId: number
  checked: boolean
  onChange: (checked: boolean) => void
  phone: boolean
}) {
  const t = useTranslations("SourceMenu.keepAll")
  const hint = useKeepAllHint(conversationId)
  const id = useId()
  return (
    <label
      htmlFor={id}
      className={cn(menuRow(phone), "cursor-pointer hover:bg-muted")}
    >
      <Files aria-hidden className="size-4 text-muted-foreground" />
      <span id={`${id}-label`}>{t("label")}</span>
      <Switch
        id={id}
        aria-labelledby={`${id}-label`}
        aria-describedby={`${id}-hint`}
        checked={checked}
        onCheckedChange={onChange}
      />
      <span
        id={`${id}-hint`}
        className="col-span-2 col-start-2 text-xs leading-5 text-muted-foreground"
      >
        {hint}
      </span>
    </label>
  )
}
