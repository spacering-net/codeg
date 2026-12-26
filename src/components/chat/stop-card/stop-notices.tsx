"use client"

import { useCallback } from "react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import type { ConversationStop } from "@/lib/agent-contract"
import { notifyStopAsks } from "@/lib/request-notify"
import { useNewlyAsking } from "@/stores/conversation-stops-store"

import { limitWords } from "./stop-view"

/** Announces the conversations that stop and ask how to go on, whichever of
 *  them is open. Mounted once in a window. */
export function StopNotices() {
  const t = useTranslations("StopCard")
  const nameOf = useSourceName()
  useNewlyAsking(
    useCallback(
      (stop: ConversationStop) => {
        const name = nameOf(stop.instance)
        const limited = limitWords(stop.failure)
        const what =
          stop.reason === "usage_limit"
            ? t(`limit.${limited === "model" ? "any" : limited}`, { name })
            : t(`title.${stop.reason}`, { name })
        notifyStopAsks(stop.conversation_id, {
          body: t("notice.named", { what }),
          redactedBody: t("notice.hidden"),
        })
      },
      [nameOf, t]
    )
  )
  return null
}
