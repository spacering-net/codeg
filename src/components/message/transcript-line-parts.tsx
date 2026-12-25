"use client"

import { useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  ArrowRightLeft,
  CircleAlert,
  Info,
  Play,
  TriangleAlert,
  type LucideIcon,
} from "lucide-react"

import { StartFreshAction } from "@/components/chat/history-unreadable"
import { useAccountName } from "@/components/chat/move-accounts"
import {
  ReconnectButton,
  ReconnectInterrupts,
  useReconnect,
} from "@/components/chat/reconnect-button"
import { isRelayNotice, RelayNoticeText } from "@/components/chat/relay-notice"
import { BrowserLink } from "@/components/ui/browser-link"
import type {
  AdaptedNoticePart,
  AdaptedSegmentBoundaryPart,
} from "@/lib/adapters/ai-elements-adapter"
import { openInSystemBrowser } from "@/lib/link-open"
import { cn } from "@/lib/utils"
import { useConnectionOfOpenTurn } from "./own-connection-context"

type Translate = ReturnType<typeof useTranslations<"ChatTranscript">>

/** An http(s) address in a notice's text, up to the first space or a closing
 *  bracket or quote; trailing punctuation is the sentence's, not the link's. */
const URL_RE = /https?:\/\/[^\s<>"'`)\]]+/g
const TRAILING_PUNCTUATION_RE = /[.,;:!?]+$/

/** `text` with every address in it a link, kept exactly as written (an
 *  OAuth link's state and callback included); `onOpen` opens one. */
export function LinkifiedText({
  text,
  onOpen,
}: {
  text: string
  onOpen: (url: string) => void
}) {
  const out: ReactNode[] = []
  let last = 0
  for (const match of text.matchAll(URL_RE)) {
    const start = match.index ?? 0
    const url = match[0].replace(TRAILING_PUNCTUATION_RE, "")
    if (!url) continue
    if (start > last) out.push(text.slice(last, start))
    out.push(
      <BrowserLink
        key={`${start}:${url}`}
        href={url}
        className="break-all text-activity-accent underline underline-offset-4"
        onClick={(event) => {
          event.preventDefault()
          onOpen(url)
        }}
      >
        {url}
      </BrowserLink>
    )
    last = start + url.length
  }
  if (last < text.length) out.push(text.slice(last))
  return <>{out}</>
}

/** A notice's words: Codeg's own from its `code` and `params`; anything
 *  else (an agent's, or a code this build doesn't know) as it was sent. The
 *  usage-limit ones have their own (`RelayNoticeText`), and so do the ones
 *  about a stop (`StopNoticeText`) and a declined request
 *  (`DeclinedNoticeText`). */
export function noticeText(part: AdaptedNoticePart, t: Translate): string {
  const params = part.params ?? {}
  switch (part.code) {
    case "requests_withdrawn": {
      const count = Number(params.count)
      return Number.isFinite(count)
        ? t("notice.requests_withdrawn", { count })
        : part.text
    }
    case "background_work_stopped":
      return t("notice.background_work_stopped", {
        tasks: listOf(params.tasks),
      })
    case "folder_config_skipped":
      return t("notice.folder_config_skipped", { path: params.path ?? "" })
    case "shared_folder_repaired":
      return t("notice.shared_folder_repaired", {
        moved: listOf(params.moved),
      })
    default:
      return part.text
  }
}

/** A newline-separated list param, as one line. */
function listOf(value: string | undefined): string {
  return (value ?? "")
    .split("\n")
    .map((entry) => entry.trim())
    .filter(Boolean)
    .join(", ")
}

function isStopNotice(part: AdaptedNoticePart): boolean {
  return part.code === "agent_restarted" || part.code === "stop_waiting"
}

/** What became of a stop the agent didn't answer. */
function StopNoticeText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("ChatTranscript")
  const nameOf = useAccountName()
  const { instance, count } = part.params ?? {}
  if (!instance) return <>{part.text}</>
  const agent = nameOf(instance)
  if (part.code === "stop_waiting") {
    return <>{t("notice.stop_waiting", { agent })}</>
  }
  // No count: nothing else ended with it.
  return (
    <>{t("notice.agent_restarted", { agent, count: Number(count) || 0 })}</>
  )
}

/** The agent asked for something this version of Codeg doesn't know. */
function DeclinedNoticeText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("ChatTranscript")
  const nameOf = useAccountName()
  const { instance, name } = part.params ?? {}
  if (!instance || !name) return <>{part.text}</>
  return <>{t("notice.request_declined", { agent: nameOf(instance), name })}</>
}

/** Beside a stop still waiting on the agent: reconnecting ends its turn now.
 *  Only while that turn is open, on a surface with a connection of its own. */
function StopWaitingAction({ part }: { part: AdaptedNoticePart }) {
  const own = useConnectionOfOpenTurn(part.itemId)
  return own ? <ReconnectNow contextKey={own.contextKey} /> : null
}

function ReconnectNow({ contextKey }: { contextKey: string }) {
  const control = useReconnect(contextKey)
  return (
    <>
      <ReconnectButton control={control} />
      <div className="basis-full">
        <ReconnectInterrupts />
      </div>
    </>
  )
}

const NOTICE_ICON = {
  info: Info,
  warning: TriangleAlert,
  error: CircleAlert,
} as const

const NOTICE_ICON_TONE = {
  info: "text-muted-foreground",
  warning: "text-tone-warning",
  error: "text-destructive/70",
} as const

/** A notice in the transcript: one muted line, its addresses links. */
export function NoticePart({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("ChatTranscript")
  const tOpen = useTranslations("Folder.chat.activity.oauth")
  const [openFailed, setOpenFailed] = useState(false)
  // Only ever on a click: opening a browser is the user's act, and the error
  // the opener gives is not shown (it can carry the link's parameters).
  const open = (url: string) => {
    setOpenFailed(false)
    void openInSystemBrowser(url).catch(() => setOpenFailed(true))
  }
  const Icon = NOTICE_ICON[part.severity]
  return (
    <div className="space-y-1" data-testid="transcript-notice">
      <div
        role="note"
        className="flex items-start gap-1.5 text-xs text-muted-foreground"
      >
        <Icon
          className={cn(
            "mt-px size-3.5 shrink-0",
            NOTICE_ICON_TONE[part.severity]
          )}
        />
        <div className="min-w-0 space-y-0.5">
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <p className="min-w-0 whitespace-pre-wrap wrap-break-word">
              {isRelayNotice(part) ? (
                <RelayNoticeText part={part} />
              ) : isStopNotice(part) ? (
                <StopNoticeText part={part} />
              ) : part.code === "request_declined" ? (
                <DeclinedNoticeText part={part} />
              ) : (
                <LinkifiedText text={noticeText(part, t)} onOpen={open} />
              )}
            </p>
            {part.code === "stop_waiting" ? (
              <StopWaitingAction part={part} />
            ) : null}
          </div>
          {part.detail ? (
            <p className="whitespace-pre-wrap wrap-break-word opacity-80">
              <LinkifiedText text={part.detail} onOpen={open} />
            </p>
          ) : null}
          {openFailed ? (
            <p className="text-tone-danger">{tOpen("openFailed")}</p>
          ) : null}
          {part.code === "history_unreadable" ? (
            <StartFreshAction part={part} />
          ) : null}
        </div>
      </div>
    </div>
  )
}

/** The line a move to another instance reads as. */
export function segmentBoundaryText(
  part: AdaptedSegmentBoundaryPart,
  t: Translate,
  nameOf: (instance: string) => string
): string {
  const names = {
    from: nameOf(part.fromInstance),
    to: nameOf(part.toInstance),
  }
  // The same account: only its session is new.
  if (part.fromInstance === part.toInstance) {
    return t("segmentBoundary.fresh", { to: names.to })
  }
  switch (part.reason) {
    case "usage_limit_auto":
    case "usage_limit_manual":
      return t("segmentBoundary.usageLimit", names)
    case "instance_removed":
      return t("segmentBoundary.instanceRemoved", names)
    default:
      return t("segmentBoundary.manual", names)
  }
}

function Divider({
  icon: Icon,
  testId,
  children,
}: {
  icon: LucideIcon
  testId: string
  children: ReactNode
}) {
  return (
    <div
      role="separator"
      data-testid={testId}
      className="flex items-center gap-2 text-xs text-muted-foreground"
    >
      <span className="h-px flex-1 bg-border" />
      <Icon className="size-3.5 shrink-0" />
      <span className="min-w-0 text-center">{children}</span>
      <span className="h-px flex-1 bg-border" />
    </div>
  )
}

/** Where the conversation moved to another instance: a divider line. */
export function SegmentBoundaryPart({
  part,
}: {
  part: AdaptedSegmentBoundaryPart
}) {
  const t = useTranslations("ChatTranscript")
  const nameOf = useAccountName()
  return (
    <Divider icon={ArrowRightLeft} testId="segment-boundary">
      {segmentBoundaryText(part, t, nameOf)}
    </Divider>
  )
}

/** Where Codeg told the agent to go on with the task on another account. */
export function ContinuationPart() {
  const t = useTranslations("ChatTranscript")
  return (
    <Divider icon={Play} testId="continuation">
      {t("continuation")}
    </Divider>
  )
}
