"use client"

/**
 * One of the owner's messages: a bubble on the right in the assistant's
 * face — its body's colour, the words in its eyes' (globals.css) — the
 * quote it replies to at its top, its images in a grid.
 * While the assistant has not started on it, "unread" sits beside the
 * bubble's foot. Once it has — the message went into a turn, or was folded
 * into the one running — a 👍 sits on the bubble's corner (10.7), popping on
 * when it comes while the message is on screen; it is codeg's receipt, not
 * the model's. Two seconds without it, a line under the bubble says what it
 * waits for: the assistant waking up, the turn before it finishing, a turn
 * about events giving way. A message whose turn never ended says so on a
 * line under it, with the way to send it again. A reminder the message
 * brought up — the owner mentioned what one waits for (6.8) — shows under
 * it too. A long message is cut at the height the conversation page cuts
 * the owner's messages at, with the way to show all of it.
 */

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import {
  Bell,
  ChevronDown,
  ChevronUp,
  CornerDownRight,
  RotateCcw,
} from "lucide-react"
import { toast } from "sonner"

import { PlainTextWithBadges } from "@/components/message/plain-text-with-badges"
import { ShimmerText } from "@/components/ui/shimmer-text"
import { personalAgentResend } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { useBotId, usePersonalAgent } from "@/contexts/personal-agent-context"
import { useCollapsibleOverflow } from "@/hooks/use-collapsible-overflow"
import type { MentionHit } from "@/lib/types"
import { cn } from "@/lib/utils"

import type { MessageItem } from "./message-items"
import { bubbleCorners, MessageRow } from "./message-row"
import { AnswerLabel } from "./answer-bar"
import { QuoteBar } from "./quote-bar"
import { num, UnreadMark, usePageScope } from "./shared"

interface ImageBlock {
  type?: string
  data?: string
  mime_type?: string
}

type OwnerItem = Extract<MessageItem, { kind: "owner" }>

/** The reminders a message brought up, as its row keeps them. */
function hitsOf(data: unknown): MentionHit[] {
  const list =
    data && typeof data === "object"
      ? (data as Record<string, unknown>).mentioned
      : null
  if (!Array.isArray(list)) return []
  return list.filter(
    (h): h is MentionHit =>
      h != null &&
      typeof h === "object" &&
      typeof (h as MentionHit).keyword === "string" &&
      typeof (h as MentionHit).text === "string"
  )
}

/** The question of the assistant's a message answers, as its row keeps it
 *  (`data.answers_item`). */
function answeredOf(data: unknown): string | null {
  const a =
    data && typeof data === "object"
      ? (data as Record<string, unknown>).answers_item
      : null
  if (!a || typeof a !== "object") return null
  const summary = (a as Record<string, unknown>).summary
  return typeof summary === "string" && summary.trim() ? summary.trim() : null
}

/** A reminder the message brought up, under it. */
function MentionNote({ hit }: { hit: MentionHit }) {
  const t = useTranslations("PersonalAgent.owner")
  return (
    <div
      data-pa-mention={hit.item_id}
      className="mt-1 flex max-w-full items-start justify-end gap-1.5 pe-1 text-[0.6875rem] leading-4 text-amber-700 dark:text-amber-300"
    >
      <Bell className="mt-px size-3 shrink-0" aria-hidden />
      <span className="min-w-0 break-words">
        {t("mentioned", { keyword: hit.keyword, text: hit.text })}
      </span>
    </div>
  )
}

/** The message's words, cut at the height the conversation page cuts the
 *  owner's messages at (`CollapsibleUserMessage`) until asked for all. */
function OwnerText({ text }: { text: string }) {
  const t = useTranslations("PersonalAgent.owner")
  const { contentRef, contentId, isOverflowing, expanded, toggle } =
    useCollapsibleOverflow<HTMLDivElement>(text)
  const clipped = !expanded
  return (
    <>
      <div
        ref={contentRef}
        id={contentId}
        data-pa-owner-text
        className={cn(
          "min-w-0",
          clipped && "max-h-60 overflow-hidden",
          clipped && isOverflowing && "collapsed-content-fade"
        )}
      >
        {/* As in any conversation: what they @-mentioned is a pill — an
            assistant's opens its conversation (D8). */}
        <PlainTextWithBadges text={text} />
      </div>
      {isOverflowing ? (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={expanded}
          aria-controls={contentId}
          data-pa-show-text
          className="mt-1 flex items-center gap-1 rounded-sm text-xs font-medium text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
        >
          {expanded ? t("showLess") : t("showMore")}
          {expanded ? (
            <ChevronUp className="size-3.5 shrink-0" aria-hidden />
          ) : (
            <ChevronDown className="size-3.5 shrink-0" aria-hidden />
          )}
        </button>
      ) : null}
    </>
  )
}

/** A message not taken this long says what it waits for. */
export const WAIT_NOTE_AFTER_MS = 2000

/** What a message not taken yet waits for. */
function useWaitNote(waiting: boolean, createdAt: string): string | null {
  const t = useTranslations("PersonalAgent.sending")
  const { snapshot } = usePersonalAgent()
  const due = Date.parse(createdAt) + WAIT_NOTE_AFTER_MS
  // Already past it when first drawn (a page opened on a waiting message),
  // or once the time comes.
  const [late, setLate] = useState(() => Date.now() >= due)
  useEffect(() => {
    if (!waiting || late) return
    const timer = window.setTimeout(
      () => setLate(true),
      Math.max(0, due - Date.now())
    )
    return () => window.clearTimeout(timer)
  }, [waiting, late, due])
  if (!waiting || !late) return null
  const status = snapshot?.status
  if (!status || status.engine !== "here") return null
  const turn = status.turn
  if (turn) {
    return turn.kind === "delivery" && turn.for_owner === false
      ? t("yielding")
      : t("afterTurn")
  }
  if (!status.connected) {
    return t("waking", { name: snapshot.agent?.name?.trim() || "" })
  }
  return null
}

export function OwnerBubble({ item }: { item: OwnerItem }) {
  const t = useTranslations("PersonalAgent.owner")
  const { row, tail } = item
  const { readOnly } = usePageScope()
  const botId = useBotId()
  const [busy, setBusy] = useState(false)
  const resentAs = num(row.data, "resent_as")
  const answered = answeredOf(row.data)
  const images = Array.isArray(row.data?.blocks)
    ? (row.data.blocks as ImageBlock[]).filter(
        (b) => b.type === "image" && b.data
      )
    : []
  const interrupted = row.status === "interrupted"
  // Folded into the reply that was already being written when it was sent.
  const merged = row.data?.merged === true && !interrupted
  const unread = row.read_at == null && !interrupted && !merged
  const received = !interrupted && (row.read_at != null || merged)
  // It pops on only when it comes while the message is on screen.
  const [receivedAtFirst] = useState(received)
  const waitNote = useWaitNote(unread && !readOnly, row.created_at)
  const hits = hitsOf(row.data)
  const stateLine = waitNote ? (
    <div
      data-pa-wait-note
      className="mt-1 flex h-5 items-center pe-1 text-[0.6875rem] whitespace-nowrap text-muted-foreground"
    >
      <ShimmerText active>{waitNote}</ShimmerText>
    </div>
  ) : merged ? (
    <div
      data-pa-state
      className="mt-1 flex h-5 items-center gap-1.5 pe-1 text-[0.6875rem] whitespace-nowrap text-muted-foreground"
    >
      <CornerDownRight className="size-3" aria-hidden />
      <span>{t("merged")}</span>
    </div>
  ) : interrupted ? (
    <div
      data-pa-state
      className="mt-1 flex h-5 items-center gap-1.5 pe-1 text-[0.6875rem] whitespace-nowrap text-muted-foreground"
    >
      <span className="text-amber-700 dark:text-amber-300">
        {t("unfinished")}
      </span>
      {resentAs != null ? (
        <span>{t("resent")}</span>
      ) : readOnly ? null : (
        <button
          type="button"
          className="inline-flex items-center gap-1 rounded-full px-1.5 text-foreground/80 transition-colors hover:text-foreground disabled:opacity-50"
          disabled={busy}
          onClick={() => {
            setBusy(true)
            personalAgentResend(row.id, botId)
              .catch((e) => toast.error(toErrorMessage(e)))
              .finally(() => setBusy(false))
          }}
        >
          <RotateCcw className="size-3" aria-hidden />
          {t("resend")}
        </button>
      )}
    </div>
  ) : null
  return (
    <MessageRow
      rowId={row.id}
      side="end"
      gap={item.gap}
      tail={tail}
      actions={{ rowId: row.id, text: row.body || null, at: row.created_at }}
      aside={unread ? <UnreadMark /> : null}
      below={
        stateLine || hits.length > 0 ? (
          <>
            {stateLine}
            {hits.map((h) => (
              <MentionNote key={h.item_id} hit={h} />
            ))}
          </>
        ) : null
      }
    >
      <div
        data-bubble
        className={cn(
          bubbleCorners("end", tail),
          "pa-owner-bubble relative min-w-0 p-3 text-sm text-foreground"
        )}
      >
        {received ? (
          <span
            data-pa-received
            role="img"
            aria-label={t("received")}
            title={t("received")}
            className={cn(
              "absolute -start-2 -bottom-2 flex size-5 items-center justify-center rounded-full border border-border bg-background text-[0.6875rem] leading-none shadow-sm select-none",
              !receivedAtFirst && "motion-pop"
            )}
          >
            👍
          </span>
        ) : null}
        {answered ? (
          <div className="mb-1">
            <AnswerLabel summary={answered} />
          </div>
        ) : null}
        {row.reply_to != null ? (
          <QuoteBar targetId={row.reply_to} tone="light" className="mb-1.5" />
        ) : null}
        {row.body ? <OwnerText text={row.body} /> : null}
        {images.length > 0 ? (
          <div
            className={cn(
              "grid gap-1.5",
              row.body && "mt-2",
              images.length > 1 ? "grid-cols-2" : "grid-cols-1"
            )}
          >
            {images.map((img, i) => (
              // A data URL from the row: next/image has nothing to optimise.
              // eslint-disable-next-line @next/next/no-img-element
              <img
                key={i}
                src={`data:${img.mime_type ?? "image/png"};base64,${img.data}`}
                alt=""
                className="max-h-48 w-full rounded-lg object-cover"
              />
            ))}
          </div>
        ) : null}
      </div>
    </MessageRow>
  )
}
