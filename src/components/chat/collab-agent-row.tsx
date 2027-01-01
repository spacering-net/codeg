"use client"

import { memo } from "react"
import { useTranslations } from "next-intl"
import { Loader2, Square } from "lucide-react"

import { CollabAgentBadge } from "@/components/message/collab-status-badge"
import {
  DelegationIdentityAvatar,
  DelegationIdentityName,
} from "@/components/message/delegation-identity"
import { NameDot } from "@/components/message/name-dot"
import { useCollabIdentity } from "@/components/message/use-collab-identity"
import { Button } from "@/components/ui/button"
import { collabAgentIsAtWork, type CollabAgent } from "@/lib/collab"
import { cn } from "@/lib/utils"

/** An agent another one started: who it is, how it stands and what it is
 *  for, with the way into its conversation and, while it has work left, the
 *  stop. `className` is the row's box, as the list it is in draws it. */
export const CollabAgentRow = memo(function CollabAgentRow({
  agent,
  onOpen,
  onStop,
  stopping,
  layout = "line",
  className,
}: {
  agent: CollabAgent
  /** `null`: nothing here can show its conversation. */
  onOpen: ((agent: CollabAgent) => void) | null
  onStop: (conversationId: number) => void
  stopping: boolean
  /** All on one line, or what it is for under the name. */
  layout?: "line" | "stacked"
  className?: string
}) {
  const t = useTranslations("Folder.chat.subAgentOverlay")
  const identity = useCollabIdentity(agent)
  const stacked = layout === "stacked"
  const name = (
    <span
      className={cn(
        "flex items-center gap-1 text-foreground",
        stacked ? "min-w-0" : "max-w-[60%] shrink-0"
      )}
    >
      <DelegationIdentityName
        identity={identity}
        className="max-w-[60%] shrink-0 truncate font-medium"
      />
      <NameDot />
      <span dir="auto" className="min-w-0 truncate" title={agent.name}>
        {agent.name}
      </span>
    </span>
  )
  const purpose = agent.title ?? agent.task
  const task = purpose ? (
    <span
      dir="auto"
      className="min-w-0 truncate text-muted-foreground"
      title={agent.task || purpose}
    >
      {purpose}
    </span>
  ) : null
  const body = (
    <>
      <DelegationIdentityAvatar identity={identity} size="overlay" />
      {stacked ? (
        <span className="flex min-w-0 flex-1 flex-col gap-1">
          <span className="flex min-w-0 items-center gap-1.5">
            {name}
            <CollabAgentBadge agent={agent} />
          </span>
          {task}
        </span>
      ) : (
        <>
          {name}
          {task}
          <span className="ms-auto shrink-0">
            <CollabAgentBadge agent={agent} />
          </span>
        </>
      )}
    </>
  )
  const box = "flex min-w-0 flex-1 items-center gap-2 text-start text-xs"
  return (
    <div data-testid="collab-agent-row" className={className}>
      {onOpen ? (
        <button
          type="button"
          onClick={() => onOpen(agent)}
          className={cn(
            box,
            "cursor-pointer rounded-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50"
          )}
        >
          {body}
        </button>
      ) : (
        <div className={box}>{body}</div>
      )}
      {collabAgentIsAtWork(agent) ? (
        <Button
          type="button"
          variant="ghost"
          size={stacked ? "icon-sm" : "icon-xs"}
          disabled={stopping}
          aria-label={t("stop", { name: agent.name })}
          title={t("stop", { name: agent.name })}
          className="shrink-0 text-muted-foreground hover:text-destructive"
          onClick={() => onStop(agent.conversation_id)}
        >
          {stopping ? (
            <span aria-hidden="true" className="inline-flex animate-spin">
              <Loader2 className="size-3" />
            </span>
          ) : (
            <Square aria-hidden="true" className="size-3" />
          )}
        </Button>
      ) : null}
    </div>
  )
})
