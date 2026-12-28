"use client"

import { useCallback } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useSourceName } from "@/components/agents/source-picker"
import { parseSourceError } from "@/lib/source-error"
import { noteSourceRefusal } from "@/stores/source-refusals-store"

/**
 * Answers whether a message was refused for what its conversation runs on: it
 * never reached the agent, and goes back into the composer. What is over the
 * composer says why, and asks where the user has to say something first; a
 * switch that didn't work is told by this.
 */
export function useSourceRefusal(): (
  error: unknown,
  conversationId: number
) => boolean {
  const t = useTranslations("SourceMenu")
  const nameOf = useSourceName()
  return useCallback(
    (error, conversationId) => {
      const refused = parseSourceError(error)
      if (refused === null) return false
      noteSourceRefusal(conversationId, refused)
      if (refused.code === "source_not_switched" && !refused.why) {
        toast.error(t("failed", { name: nameOf(refused.to) }), {
          description: refused.message || undefined,
        })
      }
      return true
    },
    [t, nameOf]
  )
}
