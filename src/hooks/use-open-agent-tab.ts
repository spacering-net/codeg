"use client"

import { useCallback } from "react"
import { toast } from "sonner"

import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { toErrorMessage } from "@/lib/app-error"

/** Opens the conversation of an agent as a tab, where the user can write to
 *  it; `then` runs once it is there. */
export function useOpenAgentTab(): (
  conversationId: number,
  then?: () => void
) => void {
  const route = useOptionalWorkbenchRoute()
  return useCallback(
    (conversationId, then) => {
      // Loaded on use: it pulls in the whole workspace, which a transcript
      // doesn't need otherwise.
      import("@/components/extensions/open-target")
        .then(({ openConversationById }) =>
          openConversationById(route, conversationId)
        )
        .then(then)
        .catch((error: unknown) => toast.error(toErrorMessage(error)))
    },
    [route]
  )
}
