"use client"

import { memo, useMemo } from "react"
import { useLocale, useTranslations } from "next-intl"
import { ChevronDown, ChevronUp } from "lucide-react"
import { cn } from "@/lib/utils"
import type { AdaptedContentPart } from "@/lib/adapters/ai-elements-adapter"
import { useCollapsibleOverflow } from "@/hooks/use-collapsible-overflow"
import {
  parseSessionMessageBatch,
  parseSessionMessageText,
  type SessionMessageSourceItem,
} from "@/lib/session-message-text"
import { ContentPartsRenderer } from "./content-parts-renderer"
import {
  SessionMessageSource,
  SessionResultCards,
} from "./session-result-cards"

function PlainUserMessage({
  parts,
  item,
  timestamp,
}: {
  parts: AdaptedContentPart[]
  item?: SessionMessageSourceItem
  timestamp?: string
}) {
  const locale = useLocale()
  const t = useTranslations("Folder.chat.messageList")
  const receivedAt = item && timestamp ? Date.parse(timestamp) : NaN
  const { contentRef, contentId, isOverflowing, expanded, toggle } =
    useCollapsibleOverflow<HTMLDivElement>(parts)
  return (
    <>
      <div
        ref={contentRef}
        id={contentId}
        data-testid="collapsible-user-message-content"
        className={cn(
          "min-w-0",
          !expanded && "max-h-60 overflow-hidden",
          !expanded && isOverflowing && "collapsed-content-fade"
        )}
      >
        <ContentPartsRenderer parts={parts} role="user" />
      </div>
      {(item || isOverflowing) && (
        <div className="flex min-w-0 items-baseline justify-end gap-2 text-muted-foreground">
          {item && <SessionMessageSource item={item} />}
          {Number.isFinite(receivedAt) && (
            <time dateTime={timestamp} className="text-xs tabular-nums">
              {new Intl.DateTimeFormat(locale, { timeStyle: "short" }).format(
                receivedAt
              )}
            </time>
          )}
          {isOverflowing && (
            <button
              type="button"
              data-testid="collapsible-user-message-toggle"
              className="flex shrink-0 items-center gap-1 text-xs hover:text-foreground"
              onClick={toggle}
              aria-expanded={expanded}
              aria-controls={contentId}
            >
              {expanded ? t("showLess") : t("showMore")}
              {expanded ? (
                <ChevronUp className="size-3.5" />
              ) : (
                <ChevronDown className="size-3.5" />
              )}
            </button>
          )}
        </div>
      )}
    </>
  )
}

export const CollapsibleUserMessage = memo(function CollapsibleUserMessage({
  parts,
  timestamp,
  resultTimestamps,
}: {
  parts: AdaptedContentPart[]
  timestamp?: string
  resultTimestamps?: readonly (string | undefined)[]
}) {
  const ordinary = useMemo(() => {
    const index = parts.findIndex((part) => part.type === "text")
    const part = parts[index]
    if (part?.type !== "text" || resultTimestamps) return { index }
    return {
      index,
      batch: parseSessionMessageBatch(part.text),
      single: parseSessionMessageText(part.text),
    }
  }, [parts, resultTimestamps])

  if (resultTimestamps) {
    const items = parts.flatMap((part, index) => {
      if (part.type !== "text") return []
      const item = parseSessionMessageText(part.text)
      return item ? [{ ...item, timestamp: resultTimestamps[index] }] : []
    })
    return <SessionResultCards items={items} />
  }

  const { index, batch, single } = ordinary
  const results = batch?.items ?? (single?.kind ? [single] : null)
  if (results) {
    return (
      <>
        <ContentPartsRenderer parts={parts.slice(0, index)} role="user" />
        <SessionResultCards
          items={results.map((item) => ({ ...item, timestamp }))}
        />
        <ContentPartsRenderer parts={parts.slice(index + 1)} role="user" />
      </>
    )
  }
  if (!single) return <PlainUserMessage parts={parts} />
  const cleaned = parts.slice()
  cleaned[index] = { type: "text", text: single.text }
  return (
    <PlainUserMessage parts={cleaned} item={single} timestamp={timestamp} />
  )
})
