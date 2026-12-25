"use client"

import { useState, type ReactNode } from "react"
import { UserRoundCog } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  instanceChoices,
  useAgentInstances,
} from "@/components/agents/instance-picker"
import { movedByHand } from "@/components/chat/move-accounts"
import { MoveDialog, type AccountMovable } from "@/components/chat/move-dialog"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

import type { MobileAction } from "../mobile-action-sheet"

/**
 * "Move to account…" for a conversation's action sheet: the desktop menus'
 * item (`MoveToAccountMenuItem`) as a sheet's row, under the same rules —
 * the agent has two accounts or more, and a person moves conversations of
 * this kind (`movedByHand`: never a delegated child). `action` is `null`
 * otherwise. `dialog` goes beside the sheet, which closes as it opens.
 */
export function useMoveToAccount(conversationId: number | null): {
  action: MobileAction | null
  dialog: ReactNode
} {
  const t = useTranslations("ConversationMove")
  const conversation = useAppWorkspaceStore((s) =>
    conversationId === null
      ? undefined
      : s.conversations.find((c) => c.id === conversationId)
  )
  // Read with the list, not as the sheet opens: a row that came in late
  // would push the others from under the finger.
  const { instances } = useAgentInstances()
  const [moving, setMoving] = useState<AccountMovable | null>(null)
  // It opens as the sheet closes (one tap) and takes over the entry the
  // sheet held: the next back closes it, not the page.
  useHistoryBackDismiss(moving !== null, () => setMoving(null))

  const movable =
    conversation !== undefined &&
    movedByHand(conversation.kind) &&
    instanceChoices(
      conversation.agent_type,
      instances,
      conversation.agent_instance
    ).shown
      ? conversation
      : null

  return {
    action: movable
      ? {
          key: "move-account",
          label: t("menuLabel"),
          icon: UserRoundCog,
          onSelect: () => setMoving(movable),
        }
      : null,
    dialog: moving ? (
      <MoveDialog
        key={moving.id}
        conversation={moving}
        onClose={() => setMoving(null)}
      />
    ) : null,
  }
}
