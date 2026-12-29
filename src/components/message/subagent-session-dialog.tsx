"use client"

/**
 * Read-only viewer for a sub-agent that ran as a session of its own.
 *
 * Grok is the case this exists for: `spawn_subagent` starts a FULL, standalone
 * session (its own directory, its own `updates.jsonl`, `session_kind:
 * "subagent"` in `summary.json`) and forwards none of the child's chunks or
 * tool calls over ACP. So there is nothing to stream into the parent
 * transcript — but the child writes its transcript to disk as it works, and
 * `get_conversation` parses any session by its native id (the sidebar hides
 * sub-agent sessions in `build_summary`; direct opens still resolve). Reading
 * that file on a timer is therefore a real live view of a running child, and
 * the same call serves a finished one. The transcript is read as items — by
 * the child's conversation when it has one (`getConversationTranscript`),
 * else by its native session id (`getSessionTranscript`, a Grok child has no
 * conversation row) — then `transcriptFromSnapshot` → per-turn views, adapted
 * like the main thread's.
 *
 * Deliberately NOT `LiveTranscriptView`/`MessageListView`: those are bound to a
 * codeg conversation row and a live ACP connection, and a grok sub-agent has
 * neither. This renders the transcript's turns directly with the shared
 * `ContentPartsRenderer`, which is what the main thread uses for each turn's
 * body anyway.
 *
 * Chrome-wise it is the same side drawer as the other two session viewers:
 * non-modal (the parent thread stays live behind it — this one keeps polling
 * a running child, so watching both at once is the point), no pointer
 * dismissal, and stackable when the card it opens from is itself inside a
 * drawer.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { AgentIcon } from "@/components/agent-icon"
import { ContentPartsRenderer } from "@/components/message/content-parts-renderer"
import { DelegationStatusIndexProvider } from "@/components/message/delegation-status-index-context"
import {
  TurnAgentProvider,
  useTurnAgent,
} from "@/components/message/turn-agent-context"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import {
  Drawer,
  DrawerContent,
  DrawerDescription,
  DrawerTitle,
  SIDE_PANEL_CONTENT_CLASS,
} from "@/components/ui/drawer"
import {
  createTimelineAdapter,
  type AdaptContext,
  type AdaptedMessage,
} from "@/lib/adapters/ai-elements-adapter"
import { toErrorMessage } from "@/lib/app-error"
import { timelineViewsOf } from "@/lib/adapters/timeline-views"
import {
  getConversationTranscript,
  getConversationTranscriptItems,
  getSessionTranscript,
  getSessionTranscriptItems,
} from "@/lib/api/history-transcript"
import type { AgentInstanceId, Item, ItemId } from "@/lib/agent-contract"
import {
  replaceItems,
  transcriptFromSnapshot,
  type ClientTranscript,
} from "@/stores/conversation-runtime/transcript"
import {
  collectDelegationStatusTasks,
  createDelegationStatusIndexer,
} from "@/lib/delegation-status-index"
import { usePageHandoffName } from "@/lib/browser/use-page-handoff-name"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

/** Re-parse cadence while the parent card says the child is still working. The
 *  child appends to its transcript continuously; this is cheap (one file parse)
 *  and stops the moment the card settles or the dialog closes. */
const LIVE_REFRESH_MS = 2000

interface Props {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** The child's native session id (`subagent.child_session_id`): what the
   *  transcript is read by when there is no `conversationId`. */
  sessionId: string
  /** The child session's conversation, when it has one: the transcript is
   *  read by it, ahead of the session id. */
  conversationId?: number | null
  agentType: AgentType
  /** The source the session is kept on; absent for the agent's own
   *  settings. */
  instance?: AgentInstanceId
  /** The sub-agent's declared type ("general-purpose", "explore", …) — the
   *  dialog's subtitle, since a child session has no user-set title. */
  subagentType?: string | null
  /** The parent's `description` argument: what this child was asked to do. */
  description?: string | null
  /** Keep re-reading the transcript while true (the child is still running). */
  live?: boolean
}

export function SubagentSessionDialog({
  open,
  onOpenChange,
  sessionId,
  agentType,
  instance,
  conversationId = null,
  subagentType,
  description,
  live = false,
}: Props) {
  const t = useTranslations("Folder.chat.contentParts")
  const sharedT = useTranslations("Folder.chat.shared")
  // The dialog is a state toggle, not a route: without a history entry behind
  // it, the back gesture unloads the whole page instead of closing the dialog.
  useHistoryBackDismiss(open, () => onOpenChange(false))
  const pageHandoffName = usePageHandoffName()
  const [transcript, setTranscript] = useState<ClientTranscript | null>(null)
  const [error, setError] = useState<string | null>(null)
  // Only the FIRST load blanks the body: a refresh that lands mid-read must not
  // flash the transcript away and bounce the scroll position.
  const [loading, setLoading] = useState(false)
  const mountedRef = useRef(true)
  // A child session large enough to parse slower than the refresh cadence would
  // otherwise stack reads: ticks would queue behind each other and an older
  // parse landing after a newer one would rewind the transcript on screen. So a
  // tick is skipped while a read is outstanding, and any read whose sequence
  // has been superseded drops its result instead of applying it.
  const inFlightRef = useRef(false)
  const seqRef = useRef(0)
  // The tool calls a snapshot trimmed that were read whole, which the next
  // snapshot trims again.
  const wholeRef = useRef(new Map<ItemId, Item>())

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const load = useCallback(
    async (initial: boolean) => {
      // An open is user-initiated and always runs; only the timer defers.
      if (!initial && inFlightRef.current) return
      const seq = ++seqRef.current
      inFlightRef.current = true
      if (initial) setLoading(true)
      try {
        const snapshot =
          conversationId != null
            ? await getConversationTranscript(conversationId)
            : await getSessionTranscript(agentType, sessionId, instance)
        if (!mountedRef.current || seq !== seqRef.current) return
        const fresh = transcriptFromSnapshot(snapshot, null)
        const whole = [...fresh.trimmed].flatMap(
          (id) => wholeRef.current.get(id) ?? []
        )
        setTranscript(replaceItems(fresh, whole))
        setError(null)
      } catch (err) {
        if (!mountedRef.current || seq !== seqRef.current) return
        // A refresh failing after a good read (the child rewrote the file
        // mid-parse) keeps the last transcript rather than replacing it with an
        // error — the next tick will very likely succeed.
        // The transport rejects with the backend's error object, not an
        // `Error`: `String()` of it is "[object Object]".
        if (initial) setError(toErrorMessage(err))
      } finally {
        // Only the newest read owns the gate: an older one finishing later must
        // not reopen it while its successor is still outstanding.
        if (seq === seqRef.current) inFlightRef.current = false
        if (mountedRef.current && initial) setLoading(false)
      }
    },
    [conversationId, agentType, sessionId, instance]
  )

  useEffect(() => {
    if (!open) return
    // eslint-disable-next-line react-hooks/set-state-in-effect -- fetch on open; the loader flips `loading` before awaiting
    void load(true)
  }, [open, load])

  useEffect(() => {
    if (!open || !live) return
    const timer = window.setInterval(() => void load(false), LIVE_REFRESH_MS)
    return () => window.clearInterval(timer)
  }, [open, live, load])

  // Once it finishes, one more read: its last words came after the last tick.
  // A read still outstanding may have begun before them, so this one replaces
  // it.
  const wasLiveRef = useRef(live)
  useEffect(() => {
    const finished = wasLiveRef.current && !live
    wasLiveRef.current = live
    if (!open || !finished) return
    inFlightRef.current = false
    // eslint-disable-next-line react-hooks/set-state-in-effect -- as above; a refresh keeps what is shown until it has read
    void load(false)
  }, [open, live, load])

  // Adapted like the main thread: one adapter for the dialog's lifetime, so a
  // refresh that changed one turn re-adapts that turn only. While the parent
  // card says the child is at work, its open turn streams.
  const [adapter] = useState(createTimelineAdapter)
  const messages = useMemo<AdaptedMessage[] | null>(() => {
    if (!transcript) return null
    const ctx: AdaptContext = {
      text: {
        attachedResources: sharedT("attachedResources"),
        toolCallFailed: sharedT("toolCallFailed"),
        pageHandoffName,
      },
      trimmed: transcript.trimmed,
    }
    return timelineViewsOf(transcript.items, transcript.turns, live).flatMap(
      (view) => adapter.adapt(view, ctx)
    )
  }, [adapter, transcript, live, sharedT, pageHandoffName])

  // The trimmed calls load their payload, as many at a time as an answer has:
  // the ones left are asked for once those are in the transcript.
  const expandingRef = useRef(false)
  useEffect(() => {
    if (!transcript || transcript.trimmed.size === 0) return
    if (expandingRef.current) return
    expandingRef.current = true
    const ids = [...transcript.trimmed]
    const read =
      conversationId != null
        ? getConversationTranscriptItems(conversationId, ids)
        : getSessionTranscriptItems(agentType, sessionId, instance, ids)
    void read.then(
      ({ items = [] }) => {
        expandingRef.current = false
        for (const item of items) wholeRef.current.set(item.id, item)
        if (!mountedRef.current) return
        setTranscript((current) =>
          current ? replaceItems(current, items) : current
        )
      },
      () => {
        expandingRef.current = false
      }
    )
  }, [transcript, conversationId, agentType, sessionId, instance])

  // The child's status rows answer to its own transcript's index, not to the
  // thread this drawer is opened from (`@/lib/delegation-status-index`). The
  // indexer keeps it across the refreshes that change no task's newest row.
  const [indexDelegationStatus] = useState(() =>
    createDelegationStatusIndexer()
  )
  const delegationStatusIndex = useMemo(
    () =>
      indexDelegationStatus(
        (messages ?? []).map((message) =>
          collectDelegationStatusTasks(message.content)
        )
      ),
    [indexDelegationStatus, messages]
  )

  // The sub-agents it started in turn are its agent's, and kept where it is.
  const thread = useTurnAgent()
  const childThread = useMemo(
    () => ({ ...thread, agentType, accountOf: () => instance ?? null }),
    [thread, agentType, instance]
  )

  const subtitle = [subagentType, description].filter(Boolean).join(" · ")

  return (
    <Drawer open={open} onOpenChange={onOpenChange} swipeDirection="right">
      <DrawerContent
        closeButtonClassName="top-2.5 right-3"
        className={SIDE_PANEL_CONTENT_CLASS}
      >
        <DrawerTitle className="sr-only">{t("agentSessionTitle")}</DrawerTitle>
        <DrawerDescription className="sr-only">
          {t("agentSessionTitle")}
        </DrawerDescription>

        <header className="flex shrink-0 items-center gap-2 border-b border-border px-4 py-3 pr-12">
          <AgentIcon agentType={agentType} className="size-4 shrink-0" />
          <div className="flex min-w-0 flex-col">
            <span className="truncate text-sm font-medium">
              {t("agentSessionTitle")}
            </span>
            {subtitle ? (
              <span className="truncate text-xs text-muted-foreground">
                {subtitle}
              </span>
            ) : null}
          </div>
          {live ? (
            <Loader2
              aria-hidden
              className="ml-auto size-3.5 shrink-0 animate-spin text-muted-foreground"
            />
          ) : null}
        </header>

        {/* No native scroll anchoring: a long reply's timeline keeps the view
            still itself as its rows are drawn and change height
            (`useTimelineWindow`), as in the transcript's own port. */}
        <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3 [overflow-anchor:none]">
          {loading && messages == null ? (
            <div className="flex h-full items-center justify-center text-xs text-muted-foreground">
              <Loader2 className="mr-2 size-3.5 animate-spin" />
              {t("agentSessionLoading")}
            </div>
          ) : error ? (
            <p className="text-xs text-destructive" role="alert">
              {error}
            </p>
          ) : messages && messages.length > 0 ? (
            <TurnAgentProvider value={childThread}>
              <DelegationStatusIndexProvider value={delegationStatusIndex}>
                <div className="flex flex-col gap-4">
                  {messages.map((message, i) => (
                    <div
                      key={`${message.id ?? "turn"}-${i}`}
                      className={cn(
                        "flex flex-col gap-2",
                        // The kickoff prompt (and any later user turn) reads as
                        // an aside — the child's own work is the content here.
                        message.role === "user" &&
                          "rounded-lg bg-muted/50 px-3 py-2 text-sm"
                      )}
                    >
                      <ContentPartsRenderer
                        parts={message.content}
                        role={message.role}
                      />
                    </div>
                  ))}
                </div>
              </DelegationStatusIndexProvider>
            </TurnAgentProvider>
          ) : (
            <p className="text-xs text-muted-foreground">
              {t("agentSessionEmpty")}
            </p>
          )}
        </div>
      </DrawerContent>
    </Drawer>
  )
}
