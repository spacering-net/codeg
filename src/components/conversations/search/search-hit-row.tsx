"use client"

import { formatDistanceToNow } from "date-fns"
import { useLocale, useTranslations } from "next-intl"
import { AgentIcon } from "@/components/agent-icon"
import { ConversationStatusDot } from "@/components/conversations/conversation-status-dot"
import type { ConversationSearchHit } from "@/lib/api/conversation-search"
import { conversationOutcome } from "@/lib/conversation-outcome"
import { formatConversationTitle } from "@/lib/conversation-title"
import { getAgentLabel } from "@/lib/custom-agents"
import { dateFnsLocale } from "@/lib/date-fns-locale"
import type { ConversationStatus } from "@/lib/types"
import { MarkedText } from "./marked-text"
import { markTerms } from "./search-terms"

export interface SearchHitRowProps {
  hit: ConversationSearchHit
  /** What was searched for: marked in the title, which comes unmarked. */
  query: string
  folderName: string | null
}

/** What a found conversation shows, in ⌘K and on the phone alike; the row it
 *  is in (what is pressed, its padding) is the caller's. */
export function SearchHitRow({ hit, query, folderName }: SearchHitRowProps) {
  const t = useTranslations("ConversationSearch.list")
  const tSearch = useTranslations("Folder.search")
  const locale = useLocale()
  const { conversation, best, matches } = hit
  const title = formatConversationTitle(conversation.title)
  // When the words shown were said, else when the conversation last moved.
  const at = best?.at ?? conversation.updated_at
  return (
    <div className="flex min-w-0 flex-1 items-start gap-2">
      <AgentIcon
        agentType={conversation.agent_type}
        className="mt-0.5 size-4 shrink-0"
      />
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <div className="flex min-w-0 items-center gap-2">
          <ConversationStatusDot
            status={conversation.status as ConversationStatus}
            stopped={conversationOutcome(conversation) === "stopped"}
          />
          {/* As wide as it is, so that one in a script that runs the other
              way still starts where the others do. */}
          <span className="min-w-0 truncate" dir="auto">
            {title ? (
              <MarkedText text={markTerms(title, query)} />
            ) : (
              tSearch("untitledConversation")
            )}
          </span>
          {matches > 1 && (
            <span className="ms-auto shrink-0 text-xs text-muted-foreground">
              {t("places", { count: matches })}
            </span>
          )}
        </div>
        {best && (
          // The label runs the way the interface does; what was said, its own.
          <p className="line-clamp-2 text-xs text-muted-foreground wrap-anywhere">
            <span className="font-medium text-foreground/80">
              {t(best.role)}
            </span>{" "}
            <bdi>
              <MarkedText text={best.excerpt} />
            </bdi>
          </p>
        )}
        <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
          {folderName && (
            <>
              <span className="min-w-0 truncate" dir="auto">
                {folderName}
              </span>
              <span aria-hidden="true">·</span>
            </>
          )}
          <span className="min-w-0 truncate">
            {getAgentLabel(conversation.agent_type)}
          </span>
          <span aria-hidden="true">·</span>
          <span className="shrink-0">
            {formatDistanceToNow(new Date(at), {
              addSuffix: true,
              locale: dateFnsLocale(locale),
            })}
          </span>
        </div>
      </div>
    </div>
  )
}
