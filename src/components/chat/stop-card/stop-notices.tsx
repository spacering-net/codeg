"use client"

import { useCallback } from "react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import type { ConversationStop } from "@/lib/agent-contract"
import { notifyStopAsks } from "@/lib/request-notify"
import { findSource, outCause } from "@/lib/source-label"
import { useNewlyAsking } from "@/stores/conversation-stops-store"
import { useSources } from "@/stores/sources-store"

import { limitWords } from "./stop-view"

/** Announces the conversations that stop and ask how to go on, whichever of
 *  them is open. Mounted once in a window. */
export function StopNotices() {
  const t = useTranslations("StopCard")
  const nameOf = useSourceName()
  const { kinds } = useSources()
  useNewlyAsking(
    useCallback(
      (stop: ConversationStop) => {
        const name = nameOf(stop.instance)
        const limited = limitWords(stop.failure)
        const reason = outCause(stop.reason, findSource(kinds, stop.instance))
        const what =
          reason === "usage_limit"
            ? t(`limit.${limited === "model" ? "any" : limited}`, { name })
            : t(`title.${reason}`, { name })
        notifyStopAsks(stop.conversation_id, {
          body: t("notice.named", { what }),
          redactedBody: t("notice.hidden"),
        })
      },
      [kinds, nameOf, t]
    )
  )
  return null
}
