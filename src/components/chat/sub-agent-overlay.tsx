"use client"

/**
 * Inline-start overlay listing the agents the conversation started
 * (`useCollabTree`), those done included: each keeps its conversation and its
 * name, and can be written to again.
 *
 * Mirrors `AgentPlanOverlay`: a bullet chip that opens into a card, and nothing
 * when there is nothing to list. Positioning (absolute inline-start/top) is
 * owned by the shared overlay-stack container in `MessageListView`, which
 * places this panel BELOW the plan panel when both are present.
 *
 * The overlay is for transcripts with no side panel (a canvas card, the
 * read-only sub-agent and task drawers); the conversation page lists the
 * sub-agents of each message in the Session Details side panel instead.
 */

import { memo, useCallback, useState } from "react"
import { useTranslations } from "next-intl"
import { BotIcon, ChevronDownIcon } from "lucide-react"

import { CollabAgentRow } from "@/components/chat/collab-agent-row"
import { CollapsedOverlayChip } from "@/components/chat/collapsed-overlay-chip"
import { useSessionViewerHost } from "@/components/message/session-viewer-host-context"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { useStopCollabAgent } from "@/hooks/use-stop-collab-agent"
import type { CollabAgent } from "@/lib/collab"

export const SubAgentOverlay = memo(function SubAgentOverlay({
  agents,
}: {
  agents: readonly CollabAgent[]
}) {
  const t = useTranslations("Folder.chat.subAgentOverlay")
  const viewerHost = useSessionViewerHost()
  const { stop, stopping } = useStopCollabAgent()
  const [expanded, setExpanded] = useState(false)
  const open = useCallback(
    (agent: CollabAgent) =>
      viewerHost?.open({
        kind: "collab",
        conversationId: agent.conversation_id,
      }),
    [viewerHost]
  )

  const count = agents.length
  if (count === 0) return null

  if (!expanded) {
    return (
      <CollapsedOverlayChip
        icon={<BotIcon className="size-3" />}
        summary={t("collapsedSummary", { count })}
        onClick={() => setExpanded(true)}
      />
    )
  }

  return (
    <div className="pointer-events-none flex max-w-[min(22rem,calc(100%-2rem))]">
      <div className="pointer-events-auto w-72 max-w-full rounded-xl border bg-card/60 hover:bg-card/95 shadow-lg backdrop-blur transition-colors supports-[backdrop-filter]:bg-card/50 supports-[backdrop-filter]:hover:bg-card/85">
        <div className="flex items-center justify-between border-b px-3 py-2">
          <div className="flex items-center gap-2 min-w-0">
            <BotIcon className="h-4 w-4 text-muted-foreground" />
            <span className="text-sm font-medium truncate">{t("title")}</span>
            <Badge variant="secondary" className="h-5">
              {count}
            </Badge>
          </div>
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            aria-label={t("collapseAria")}
            onClick={() => setExpanded(false)}
          >
            <ChevronDownIcon className="h-4 w-4" />
          </Button>
        </div>

        <div className="max-h-96 overflow-y-auto p-2 space-y-1.5">
          {agents.map((agent) => (
            <CollabAgentRow
              key={agent.conversation_id}
              agent={agent}
              layout="stacked"
              onOpen={viewerHost ? open : null}
              onStop={stop}
              stopping={stopping.has(agent.conversation_id)}
              className="flex w-full items-center gap-2 rounded-lg border bg-transparent px-2 py-1.5 transition-colors hover:bg-muted/60"
            />
          ))}
        </div>
      </div>
    </div>
  )
})
