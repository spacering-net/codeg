import { useCallback } from "react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import type { AgentInstanceId, OutReason } from "@/lib/agent-contract"

/** Says that one picked for what comes next can't be used any more. */
export function useGoneTitle(): (
  id: AgentInstanceId,
  because: OutReason
) => string {
  const t = useTranslations("SourceNeeded.gone")
  const nameOf = useSourceName()
  return useCallback(
    (id, because) => {
      const name = nameOf(id)
      switch (because) {
        case "removed":
        case "turned_off":
        case "not_in_this_folder":
          return t(because, { name })
        default:
          return t("other", { name })
      }
    },
    [nameOf, t]
  )
}
