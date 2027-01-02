"use client"

import { memo, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  BellIcon,
  ChevronDown,
  ChevronUp,
  ClipboardListIcon,
  MessageCircleReplyIcon,
} from "lucide-react"

import { MessageResponse } from "@/components/ai-elements/message"
import { DelegationIdentityGlyph } from "@/components/message/delegation-identity"
import { useSessionViewerHost } from "@/components/message/session-viewer-host-context"
import { useTurnAgent } from "@/components/message/turn-agent-context"
import { useCollabSession } from "@/components/message/use-collab-session"
import { useCollapsibleOverflow } from "@/hooks/use-collapsible-overflow"
import { useCollabSelect } from "@/hooks/use-collab-tree"
import type { DelegationIdentity } from "@/hooks/use-delegation-card-model"
import type { AdaptedAgentMessagesPart } from "@/lib/adapters/ai-elements-adapter"
import type { AgentMessage } from "@/lib/agent-messages"
import { collabAgent } from "@/lib/collab"
import { cn } from "@/lib/utils"

/**
 * What other agents told this one to set it to work (`joinsReply`: the rest is
 * a step of its reply, `AgentMessageRow`), one after the other: who from, and
 * the words as they wrote them. Not the user's, so no bubble.
 */
export const AgentMessagesPart = memo(function AgentMessagesPart({
  part,
}: {
  part: AdaptedAgentMessagesPart
}) {
  return (
    <div className="space-y-2">
      {part.messages.map((message, index) => (
        <AgentMessageCard key={index} message={message} />
      ))}
    </div>
  )
})

/** Who a message is from, or what it is about, and the way into that
 *  conversation. */
export function useMessageSender(message: AgentMessage) {
  const { conversationId } = useTurnAgent()
  const viewerHost = useSessionViewerHost()
  const from = "sessionId" in message ? message : null
  const sender = useCollabSelect(conversationId, (tree) =>
    collabAgent(tree, from?.sessionId)
  )
  const { identity, title } = useCollabSession(sender, from ?? undefined)
  return {
    /** The words its line begins with (`collab.from`). */
    lead:
      message.kind === "notice" && message.sessionId === null
        ? ("self" as const)
        : message.kind,
    identity,
    title,
    openSession:
      sender && !sender.deleted && viewerHost
        ? () =>
            viewerHost.open({
              kind: "collab",
              conversationId: sender.conversation_id,
            })
        : null,
  }
}

function AgentMessageCard({ message }: { message: AgentMessage }) {
  const t = useTranslations("Folder.chat.collab")
  const tList = useTranslations("Folder.chat.messageList")
  const { lead, identity, title, openSession } = useMessageSender(message)
  const { contentRef, contentId, isOverflowing, expanded, toggle } =
    useCollapsibleOverflow<HTMLDivElement>(message)
  const agent = (words: ReactNode) =>
    openSession ? (
      <button
        type="button"
        onClick={openSession}
        className="rounded-sm font-semibold text-foreground underline-offset-2 hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        {words}
      </button>
    ) : (
      <span className="font-semibold text-foreground">{words}</span>
    )

  const notes = notesOf(message, t)
  return (
    <section
      data-testid="agent-message"
      data-kind={message.kind}
      className="overflow-hidden rounded-lg border border-border bg-activity-surface text-sm ws-msg-card"
    >
      <div className="flex min-h-8 min-w-0 items-center gap-2 px-3 text-xs text-muted-foreground">
        <span
          aria-hidden="true"
          className="flex size-4 shrink-0 items-center justify-center [&_svg]:size-3.5"
        >
          <MessageGlyph message={message} identity={identity} />
        </span>
        <span dir="auto" className="min-w-0 truncate">
          {t.rich(`from.${lead}`, { name: title, agent })}
        </span>
        {message.kind === "report" && message.status !== "completed" ? (
          <span
            className={cn(
              "ms-auto shrink-0",
              message.status === "failed" && "text-tone-danger"
            )}
          >
            {t(`status.${message.status}`)}
          </span>
        ) : null}
      </div>
      {message.body || notes.length > 0 ? (
        <div
          ref={contentRef}
          id={contentId}
          className={cn(
            "border-t border-foreground/5 px-3 py-2.5",
            !expanded && "max-h-72 overflow-hidden",
            !expanded && isOverflowing && "collapsed-content-fade"
          )}
        >
          {notes.map((note, i) => (
            <p
              key={i}
              dir="auto"
              className="mb-1.5 break-words text-xs text-muted-foreground"
            >
              {note}
            </p>
          ))}
          <MessageResponse>{message.body}</MessageResponse>
        </div>
      ) : null}
      {isOverflowing ? (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={expanded}
          aria-controls={contentId}
          className="flex w-full items-center justify-center gap-1 border-t border-foreground/5 px-3 py-1.5 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
        >
          {expanded ? tList("showLess") : tList("showMore")}
          {expanded ? (
            <ChevronUp className="size-3.5 shrink-0" />
          ) : (
            <ChevronDown className="size-3.5 shrink-0" />
          )}
        </button>
      ) : null}
    </section>
  )
}

export function MessageGlyph({
  message,
  identity,
}: {
  message: AgentMessage
  identity: DelegationIdentity
}) {
  switch (message.kind) {
    case "report":
    case "message":
      return <DelegationIdentityGlyph identity={identity} />
    case "notice":
      return <BellIcon />
    case "answer":
      return <MessageCircleReplyIcon />
    case "task":
      return <ClipboardListIcon />
  }
}

/** What Codeg adds to a message, in the reader's language. */
export function notesOf(
  message: AgentMessage,
  t: ReturnType<typeof useTranslations<"Folder.chat.collab">>
): string[] {
  const notes: string[] = []
  if ("again" in message && message.again) notes.push(t("again"))
  if (message.kind === "message" && message.crossed) notes.push(t("crossed"))
  if (message.kind === "report") {
    const place = [message.branch, message.directory].filter(Boolean)
    if (place.length > 0) notes.push(place.join(" · "))
    if (message.userSpoke) notes.push(t("userSpoke"))
    for (const what of message.denied) notes.push(t("refused", { what }))
  }
  return notes
}
