"use client"

import { useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import {
  CircleAlert,
  Info,
  Play,
  TriangleAlert,
  type LucideIcon,
} from "lucide-react"

import { useSourceName } from "@/components/agents/source-picker"
import {
  ReconnectButton,
  ReconnectInterrupts,
  useReconnect,
} from "@/components/chat/reconnect-button"
import { BrowserLink } from "@/components/ui/browser-link"
import type { AdaptedNoticePart } from "@/lib/adapters/ai-elements-adapter"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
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
 *  ones that name an agent or a source have their own: a stop
 *  (`StopNoticeText`), a declined request (`DeclinedNoticeText`), a switch
 *  that didn't work (`NotSwitchedNoticeText`), or not as it was to
 *  (`NotKeptWholeNoticeText`). */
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
    case "history_unreadable":
      return t("notice.history_unreadable")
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

/** The agent of a source: what it did isn't its source's doing. */
function agentOf(instance: AgentInstanceId): string {
  return getAgentLabel(parseAgentInstanceId(instance)?.kind ?? instance)
}

/** What became of a stop the agent didn't answer. */
function StopNoticeText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("ChatTranscript")
  const { instance, count } = part.params ?? {}
  if (!instance) return <>{part.text}</>
  const agent = agentOf(instance)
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
  const { instance, name } = part.params ?? {}
  if (!instance || !name) return <>{part.text}</>
  return <>{t("notice.request_declined", { agent: agentOf(instance), name })}</>
}

/** Going on with another source didn't work, though nobody asked for it. */
function NotSwitchedNoticeText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("ChatTranscript")
  const nameOf = useSourceName()
  const { to, error } = part.params ?? {}
  if (!to || !error) return <>{part.text}</>
  return <>{t("notice.not_switched", { name: nameOf(to), error })}</>
}

/** Only the latest of the conversation went along to another source. */
function NotKeptWholeNoticeText({ part }: { part: AdaptedNoticePart }) {
  const t = useTranslations("ChatTranscript")
  const nameOf = useSourceName()
  const { to } = part.params ?? {}
  if (!to) return <>{part.text}</>
  return <>{t("notice.not_kept_whole", { name: nameOf(to) })}</>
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
              {isStopNotice(part) ? (
                <StopNoticeText part={part} />
              ) : part.code === "request_declined" ? (
                <DeclinedNoticeText part={part} />
              ) : part.code === "not_switched" ? (
                <NotSwitchedNoticeText part={part} />
              ) : part.code === "not_kept_whole" ? (
                <NotKeptWholeNoticeText part={part} />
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
        </div>
      </div>
    </div>
  )
}

/** A line across the transcript, with words in its middle. */
export function Divider({
  icon: Icon,
  testId,
  children,
}: {
  icon?: LucideIcon
  testId: string
  children: ReactNode
}) {
  return (
    <div
      role="note"
      data-testid={testId}
      className="flex items-center gap-2 text-xs text-muted-foreground"
    >
      <span className="h-px flex-1 bg-border" />
      {Icon ? <Icon className="size-3.5 shrink-0" /> : null}
      {/* Chinese breaks where a phrase ends, not within a word. */}
      <span className="min-w-0 text-center break-keep wrap-break-word text-balance">
        {children}
      </span>
      <span className="h-px flex-1 bg-border" />
    </div>
  )
}

/** Where Codeg told the agent to go on with the task on another source. */
export function ContinuationPart() {
  const t = useTranslations("ChatTranscript")
  return (
    <Divider icon={Play} testId="continuation">
      {t("continuation")}
    </Divider>
  )
}
