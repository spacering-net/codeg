"use client"

import { useTranslations } from "next-intl"

import { CollabAgentRow } from "@/components/chat/collab-agent-row"
import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { useStopCollabAgent } from "@/hooks/use-stop-collab-agent"
import type { CollabAgent } from "@/lib/collab"

import { useMobileNavActions } from "../mobile-navigator"

/** The agents a conversation started, from the bottom of the screen: a tap
 *  opens one's conversation, over this one, and those with work left can be
 *  stopped. */
export function MobileSubAgentsSheet({
  open,
  onOpenChange,
  agents,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  agents: readonly CollabAgent[]
}) {
  const t = useTranslations("Mobile.conversation")
  const { push } = useMobileNavActions()
  const { stop, stopping } = useStopCollabAgent()
  useHistoryBackDismiss(open, () => onOpenChange(false))
  return (
    <Drawer
      open={open}
      onOpenChange={onOpenChange}
      swipeDirection="down"
      modal
      disablePointerDismissal={false}
    >
      <DrawerContent
        showCloseButton={false}
        className="max-h-[80vh] p-0 pb-[var(--safe-bottom)] md:mx-auto md:max-w-lg"
      >
        <DrawerTitle className="shrink-0 border-b border-border/60 px-4 pt-4 pb-3 text-base font-semibold">
          {t("subAgents", { count: agents.length })}
        </DrawerTitle>
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain py-1">
          {agents.map((agent) => (
            <CollabAgentRow
              key={agent.conversation_id}
              agent={agent}
              layout="stacked"
              onOpen={({ conversation_id }) => {
                onOpenChange(false)
                push({ v: "conv", id: conversation_id })
              }}
              onStop={stop}
              stopping={stopping.has(agent.conversation_id)}
              className="flex min-h-14 items-center gap-2 px-4 py-2 active:bg-muted"
            />
          ))}
        </div>
      </DrawerContent>
    </Drawer>
  )
}
