"use client"

import { useCallback, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { stopCollabAgent } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"

const NO_IDS: ReadonlySet<number> = new Set()

/** Stops an agent another one started, with those under it. `stopping`: the
 *  ones a stop is on its way to. */
export function useStopCollabAgent(): {
  stop: (conversationId: number) => void
  stopping: ReadonlySet<number>
} {
  const t = useTranslations("Folder.chat.subAgentOverlay")
  const [stopping, setStopping] = useState(NO_IDS)
  const stop = useCallback(
    (conversationId: number) => {
      setStopping((prev) => new Set(prev).add(conversationId))
      stopCollabAgent(conversationId)
        .catch((error: unknown) =>
          toast.error(t("stopFailed"), { description: toErrorMessage(error) })
        )
        .finally(() =>
          setStopping((prev) => {
            const next = new Set(prev)
            next.delete(conversationId)
            return next
          })
        )
    },
    [t]
  )
  return { stop, stopping }
}
