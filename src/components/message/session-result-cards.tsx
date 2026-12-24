"use client"

import { useEffect, useId, useState } from "react"
import { useLocale, useTranslations } from "next-intl"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { getFolderConversation } from "@/lib/api"
import { formatConversationTitle } from "@/lib/conversation-title"
import type { SessionMessageSourceItem } from "@/lib/session-message-text"
import type { DbConversationSummary } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabActions } from "@/stores/tab-store"
import { ContentPartsRenderer } from "./content-parts-renderer"
import { useSessionMessageJump } from "./session-message-anchor"

export function SessionMessageSource({
  item,
}: {
  item: SessionMessageSourceItem
}) {
  const t = useTranslations("Folder.chat.messageList")
  const id = Number(item.source)
  const cached = useAppWorkspaceStore((state) =>
    state.conversations.find((candidate) => candidate.id === id)
  )
  const [fetched, setFetched] = useState<DbConversationSummary>()
  const { openTab } = useTabActions()
  const route = useOptionalWorkbenchRoute()
  const conversation = cached ?? (fetched?.id === id ? fetched : undefined)
  useEffect(() => {
    if (cached) return
    let current = true
    void getFolderConversation(id, { tailTurns: 0 })
      .then(({ summary }) => {
        if (current) setFetched(summary)
      })
      .catch(() => {})
    return () => {
      current = false
    }
  }, [cached, id])

  const title =
    formatConversationTitle(conversation?.title).trim() || `#${item.source}`
  const label = t("sessionMessageSource", { session: title })
  return (
    <button
      type="button"
      className="min-w-0 truncate text-xs underline-offset-4 enabled:cursor-pointer enabled:hover:text-foreground enabled:hover:underline"
      title={label}
      disabled={!conversation}
      onClick={() => {
        if (!conversation) return
        useSessionMessageJump.setState({
          pending: item.anchor
            ? { conversationId: id, anchor: item.anchor }
            : null,
        })
        route?.openConversations()
        openTab(
          conversation.folder_id,
          id,
          conversation.agent_type,
          true,
          conversation.title ?? undefined
        )
      }}
    >
      {label}
    </button>
  )
}

type ResultItem = SessionMessageSourceItem & { timestamp?: string }

export function SessionResultCards({ items }: { items: ResultItem[] }) {
  const t = useTranslations("Folder.chat.messageList")
  const locale = useLocale()
  const id = useId()
  const [openItems, setOpenItems] = useState<ReadonlySet<number>>(
    () => new Set()
  )
  const grouped = items.length > 1
  const allOpen = items.every((_, index) => openItems.has(index))
  const timeFormat = new Intl.DateTimeFormat(locale, { timeStyle: "short" })
  const bySource = new Map<string, { item: ResultItem; index: number }[]>()
  items.forEach((item, index) => {
    const entries = bySource.get(item.source) ?? []
    entries.push({ item, index })
    bySource.set(item.source, entries)
  })
  return (
    <div className={cn("min-w-0", grouped && "w-md max-w-full space-y-2")}>
      {grouped && (
        <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
          <span className="text-sm font-medium">
            {t(
              items.every((item) => item.kind === "reply")
                ? "sessionReplyCount"
                : "sessionResultCount",
              { count: items.length }
            )}
          </span>
          <button
            type="button"
            className="cursor-pointer text-xs text-muted-foreground hover:text-foreground"
            aria-expanded={allOpen}
            onClick={() =>
              setOpenItems(
                allOpen ? new Set() : new Set(items.map((_, index) => index))
              )
            }
          >
            {t(allOpen ? "sessionCollapseAll" : "sessionExpandAll")}
          </button>
        </div>
      )}
      {[...bySource.entries()].map(([source, entries]) => (
        <div
          key={source}
          className={cn(
            grouped && "space-y-2 rounded-xl bg-background/50 px-3 py-2"
          )}
        >
          {entries.map(({ item, index }, position) => {
            const expanded = openItems.has(index)
            const timestamp = item.timestamp ? Date.parse(item.timestamp) : NaN
            const status =
              item.stopReason === "end_turn" ||
              (!item.stopReason && item.kind === "reply")
                ? "sessionResultCompleted"
                : item.stopReason &&
                    /fail|error|rejected|auth_required/.test(item.stopReason)
                  ? "sessionResultFailed"
                  : item.stopReason
                    ? "sessionResultInterrupted"
                    : null
            const glyph =
              status === "sessionResultCompleted"
                ? "✓"
                : status === "sessionResultFailed"
                  ? "✕"
                  : "⚠"
            const metadata = [
              item.messageId && `msg ${item.messageId}`,
              item.turnId && `turn ${item.turnId}`,
              item.bytes !== undefined && `${item.bytes} B`,
              item.stopReason,
            ].filter(Boolean)
            const detailId = `${id}-${index}`
            const kind = (
              <span className="flex shrink-0 items-center gap-1.5">
                <span className="rounded-full bg-muted/70 px-1.5 py-0.5 text-xs">
                  {t(
                    item.kind === "reply"
                      ? "sessionDirectedReply"
                      : "sessionDelegationResult"
                  )}
                  {position === 0 && entries.length > 1
                    ? ` ×${entries.length}`
                    : null}
                </span>
                {status && (
                  <span role="img" aria-label={t(status)} title={t(status)}>
                    {glyph}
                  </span>
                )}
              </span>
            )
            return (
              <div key={item.messageId ?? index} className="min-w-0 space-y-1">
                {grouped && (
                  <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-1 text-muted-foreground">
                    {kind}
                    <SessionMessageSource item={item} />
                    {Number.isFinite(timestamp) && (
                      <time
                        dateTime={item.timestamp}
                        className="ml-auto text-xs tabular-nums"
                      >
                        {timeFormat.format(timestamp)}
                      </time>
                    )}
                  </div>
                )}
                <div id={detailId}>
                  {expanded ? (
                    <>
                      <ContentPartsRenderer
                        parts={[{ type: "text", text: item.text }]}
                        role="user"
                      />
                      {metadata.length > 0 && (
                        <div className="mt-1 font-mono text-xs break-all text-muted-foreground">
                          {metadata.join(" · ")}
                        </div>
                      )}
                    </>
                  ) : (
                    <div className="line-clamp-2 whitespace-pre-wrap wrap-break-word text-sm">
                      {item.text}
                    </div>
                  )}
                </div>
                <div className="flex min-w-0 flex-wrap items-baseline justify-end gap-x-2 gap-y-1 text-muted-foreground">
                  {!grouped && <span className="mr-auto">{kind}</span>}
                  {!grouped && <SessionMessageSource item={item} />}
                  <button
                    type="button"
                    className="shrink-0 cursor-pointer text-xs hover:text-foreground"
                    aria-controls={detailId}
                    aria-expanded={expanded}
                    onClick={() =>
                      setOpenItems((previous) => {
                        const next = new Set(previous)
                        if (next.has(index)) next.delete(index)
                        else next.add(index)
                        return next
                      })
                    }
                  >
                    {t(expanded ? "showLess" : "showMore")}
                  </button>
                </div>
              </div>
            )
          })}
        </div>
      ))}
    </div>
  )
}
