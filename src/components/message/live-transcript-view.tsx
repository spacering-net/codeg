"use client"

/**
 * Shared read-only live-transcript surface: the same `MessageListView` used by
 * the main conversation panel, without the input bar, send signal, or
 * reload/new-session handlers — plus the child connection's blocking prompts
 * that resolve WITHOUT driving a new turn (permission request, codeg-mcp
 * `ask_user_question`, Grok plan approval), answered through the viewed
 * connection id.
 *
 * Extracted from the delegation sub-agent dialog so other embeds (the work-task
 * transcript viewer) reuse the exact same streaming pipeline. The host owns the
 * chrome (Dialog/Drawer + header) and, when the viewed connection is not a
 * delegation child already attached by its parent, the host also owns the
 * `attachDelegationChild`/`detachDelegationChild` lifecycle.
 *
 * Streaming: while mounted, the connection's live message and status (from
 * `acp-connections-context`) are mirrored into the runtime session for
 * `conversationId` so `MessageListView` shows real-time deltas. Persistence of
 * completed turns comes from the broker's own DB writes, surfaced via
 * `useConversationDetail`. The last viewer to close drops the runtime session
 * so the next open starts from a fresh persisted fetch.
 */

import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useSyncExternalStore,
} from "react"

import {
  MessageListView,
  type LiveRunsSource,
  type ResolvedMessageGroup,
} from "@/components/message/message-list-view"
import { useConversationDetail } from "@/hooks/use-conversation-detail"
import { useConversationRuntimeActions } from "@/stores/conversation-runtime-store"
import {
  extractPermissionToolCallId,
  useConnectionStore,
  type ConnectionState,
} from "@/contexts/acp-connections-context"
import { ConnectionBlockingPrompts } from "@/components/chat/connection-blocking-prompts"
import { ActivityLiveProvider } from "@/components/message/activity/activity-live-context"
import { EMPTY_TOOL_APPROVALS } from "@/lib/activity/approval"
import { blockingPrompts } from "@/lib/blocking-prompts"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"

export function useConnectionStateById(
  connectionId: string | null
): ConnectionState | undefined {
  const store = useConnectionStore()
  const subscribe = useCallback(
    (cb: () => void) => {
      if (!connectionId) return () => {}
      return store.subscribeKey(connectionId, cb)
    },
    [store, connectionId]
  )
  const getSnapshot = useCallback(
    () => (connectionId ? store.getConnection(connectionId) : undefined),
    [store, connectionId]
  )
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

// The message navigator and the transcript drawer can show the same
// child together. Only the first remaining viewer drives its runtime. Both
// keep observing connection transitions so either can take over mid-turn.
interface TranscriptReaders {
  viewers: Set<string>
  cancelSync?: () => void
}
const readersByConversation = new Map<number, TranscriptReaders>()

function useTranscriptOwner(conversationId: number) {
  const viewer = useId()
  const { removeConversation } = useConversationRuntimeActions()
  useEffect(() => {
    let readers = readersByConversation.get(conversationId)
    if (!readers) {
      readers = { viewers: new Set() }
      readersByConversation.set(conversationId, readers)
    }
    readers.viewers.add(viewer)
    return () => {
      readers.viewers.delete(viewer)
      if (readers.viewers.size > 0) return
      readersByConversation.delete(conversationId)
      readers.cancelSync?.()
      removeConversation(conversationId)
    }
  }, [conversationId, removeConversation, viewer])

  return useCallback(() => {
    const readers = readersByConversation.get(conversationId)
    return readers?.viewers.values().next().value === viewer ? readers : null
  }, [conversationId, viewer])
}

/**
 * Bridge the connection's `liveMessage` and status transitions into the
 * runtime session for `conversationId`, so the read-only `MessageListView`
 * sees streaming turns and turn completions while the viewer is open.
 *
 * Mirrors the effects in `conversation-detail-panel.tsx`, with one concern
 * specific to a read-only viewer:
 *
 *  **Close-mid-stream / reopen-after-complete.** The cleanup of the
 *  mirror-live effect intentionally does not clear `liveMessage` while
 *  still prompting (so it remains promotable for the completeTurn edge).
 *  If the user closes the viewer during that window and the session later
 *  finishes, no bridge is running to dispatch `completeTurn`, leaving stale
 *  `liveMessage` in runtime state. On reopen, `fetchDetail`'s active-data
 *  guard would skip the refetch and the user would see a stale partial
 *  transcript. The last viewer to unmount calls `removeConversation`
 *  so the next open fetches the persisted detail from scratch.
 *
 * The detail-fetch no longer races the streaming bridge: the viewer's mount
 * fetch uses `preserveLive: true`, so `FETCH_DETAIL_SUCCESS` keeps the bridged
 * `liveMessage` instead of wiping it — no re-bridge effect is needed.
 *
 * One more case is handled explicitly: **reopen-after-completion.** If the
 * viewer mounts onto a session that already finished but whose connection
 * still holds its final `liveMessage` (kept for a short grace period after
 * completion), the streaming→settled `completeTurn` edge never fires and the
 * non-live mirror is rejected while the detail loads — so the
 * adopt-settled-reply effect promotes that retained reply directly, covering
 * the window before the persisted transcript catches up.
 */
export function useLiveTranscriptBridge(
  conversationId: number,
  connState: ConnectionState | undefined,
  kickoffText?: string | null
) {
  const getOwnedTranscript = useTranscriptOwner(conversationId)
  const {
    setLiveMessage,
    completeTurn,
    syncTurnMetadata,
    refetchDetail,
    setLiveOwnsActiveTurn,
  } = useConversationRuntimeActions()

  // Enter viewer mode: mark the session live-owned and record the known
  // kickoff text. `getTimelineTurns` then (a) synthesizes the kickoff user
  // turn from this text while the persisted transcript still lags the live
  // stream, so the user message shows immediately, and (b) strips the
  // persisted copy of the reply while the live/local reply is present, so it
  // never duplicates the stream. Re-applies if `kickoffText` resolves late
  // (harmless).
  useEffect(() => {
    if (getOwnedTranscript())
      setLiveOwnsActiveTurn(conversationId, true, kickoffText ?? null)
  }, [conversationId, kickoffText, getOwnedTranscript, setLiveOwnsActiveTurn])

  // Single persisted-detail fetch on mount, always `preserveLive: true` so the
  // bridged/promoted reply is never wiped — the render-time projection above
  // handles dedup against the persisted copy. No settle-time refetch: when the
  // session finishes, `completeTurn` promotes its (complete) live reply into
  // localTurns, which the projection keeps showing; replacing it from the DB
  // would race the still-lagging transcript and could blank the reply.
  useEffect(() => {
    if (getOwnedTranscript())
      refetchDetail(conversationId, { preserveLive: true })
  }, [conversationId, getOwnedTranscript, refetchDetail])

  const connStatus = connState?.status ?? null
  const liveMessage = connState?.liveMessage ?? null

  // Backfill token usage / duration / model into the promoted reply once the
  // session's persisted transcript catches up. `completeTurn` lands the
  // streamed reply WITHOUT those fields — `buildStreamingTurnsFromLiveMessage`
  // carries no usage data; it comes from the DB parser — so without this the
  // post-stream stats row stays blank. Mirrors `conversation-detail-panel.tsx`:
  // a delayed, self-retrying DB roundtrip that PATCHes metadata onto the
  // existing `localTurns` (it never replaces them, so the kept live reply is
  // not blanked, unlike a `refetchDetail`). Cancel the previous sync before
  // starting a new one, and when the last viewer closes.
  const startMetadataSync = useCallback(() => {
    const readers = getOwnedTranscript()
    if (!readers || conversationId <= 0) return
    readers.cancelSync?.()
    readers.cancelSync = syncTurnMetadata(conversationId)
  }, [conversationId, getOwnedTranscript, syncTurnMetadata])

  const connStatusRef = useRef(connStatus)
  useEffect(() => {
    connStatusRef.current = connStatus
  }, [connStatus])

  // When connStatus transitions away from "prompting", completeTurn snapshots
  // and promotes the live reply. This stays correct across the transition
  // because the mirror-live effect's cleanup gates on `connStatusRef` (which
  // still reads "prompting" at cleanup time, since React updates it only in a
  // later setup pass) rather than on effect declaration order. We also latch
  // whether we ever observed streaming this mount, so the adopt-settled-reply
  // effect below can tell a fresh "reopened after the session already
  // finished" mount from a normal streaming→settled handoff.
  const prevStatusRef = useRef(connStatus)
  const everPromptingRef = useRef(connStatus === "prompting")
  useEffect(() => {
    const wasPrompting = prevStatusRef.current === "prompting"
    prevStatusRef.current = connStatus
    if (connStatus === "prompting") everPromptingRef.current = true
    if (!wasPrompting || connStatus === "prompting" || !getOwnedTranscript())
      return
    completeTurn(conversationId, liveMessage)
    startMetadataSync()
  }, [
    connStatus,
    liveMessage,
    conversationId,
    completeTurn,
    getOwnedTranscript,
    startMetadataSync,
  ])

  useEffect(() => {
    if (!getOwnedTranscript()) return
    if (liveMessage != null) {
      setLiveMessage(conversationId, liveMessage, connStatus === "prompting")
    }
    return () => {
      if (connStatusRef.current !== "prompting" && getOwnedTranscript()) {
        setLiveMessage(conversationId, null)
      }
    }
  }, [
    liveMessage,
    connStatus,
    conversationId,
    getOwnedTranscript,
    setLiveMessage,
  ])

  // Adopt-settled-reply: handle reopening the viewer onto a session that
  // ALREADY finished but whose connection still carries its final liveMessage
  // (kept for CHILD_DETACH_GRACE_MS after completion to bridge DB lag). For
  // such a mount the streaming→settled completeTurn edge never fires (we never
  // saw "prompting"), and the non-live mirror above is rejected by the
  // SET_LIVE_MESSAGE guard while the mount fetch is loading — so without this
  // the final reply would vanish whenever the persisted transcript still lags
  // (empty / user-only / partial detail). Adopt the retained reply directly:
  // bridge it as live (a one-shot session's liveMessage is unambiguously its
  // own reply, never a stale reconnect replay) then promote it to a COMPLETED
  // local turn (no streaming affordance), where the `liveOwnsActiveTurn`
  // projection keeps it and dedupes the persisted copy once the DB catches up.
  // Runs at most once, and never when streaming was observed (that path
  // promotes via the settled edge).
  const adoptedRef = useRef(false)
  useEffect(() => {
    if (adoptedRef.current || everPromptingRef.current) return
    if (connStatus == null || connStatus === "prompting") return
    if (liveMessage == null) return
    adoptedRef.current = true
    if (!getOwnedTranscript()) return
    setLiveMessage(conversationId, liveMessage, true)
    completeTurn(conversationId, liveMessage)
    startMetadataSync()
  }, [
    connStatus,
    liveMessage,
    conversationId,
    getOwnedTranscript,
    setLiveMessage,
    completeTurn,
    startMetadataSync,
  ])
}

interface LiveTranscriptViewProps {
  conversationId: number
  /** Live connection to mirror from; null renders the persisted transcript
   *  only. The host attaches/detaches non-delegation connections itself. */
  connectionId: string | null
  agentType: AgentType | null
  /**
   * The kickoff prompt text, known synchronously by the host. Surfaced so the
   * kickoff user turn can be shown immediately while the persisted transcript
   * still lags the live stream (agent CLIs write their JSONL asynchronously).
   */
  kickoffText?: string | null
  /** Pure per-user-turn phase label (see `MessageListView.userTurnHeader`). */
  userTurnHeader?: ((group: ResolvedMessageGroup) => string | null) | null
}

export function LiveTranscriptView({
  conversationId,
  connectionId,
  agentType,
  kickoffText,
  userTurnHeader = null,
}: LiveTranscriptViewProps) {
  const conn = useConnectionStateById(connectionId)
  const connStatus = conn?.status ?? null
  // The agent behind this transcript: the host's word for it, else the viewed
  // connection's own.
  const transcriptAgent = agentType ?? conn?.agentType ?? null
  const isStreaming = connStatus === "prompting"

  // Only the shared bridge fetches the transcript.
  const { loading, error, acpLoadError } = useConversationDetail(
    conversationId,
    { enabled: false }
  )

  // While streaming, mask loading as false: the live bridge owns the reply and
  // the synthesized kickoff covers the user turn, so we don't want a skeleton
  // over the live stream. Passed to MessageListView only.
  const detailLoading = isStreaming ? false : loading

  useLiveTranscriptBridge(conversationId, conn, kickoffText)

  // The session runs with the user's configured permission level, so it may
  // raise a permission request; it may also call the codeg-mcp
  // `ask_user_question` tool or (Grok) `exit_plan_mode`. All three are
  // blocking prompts resolved WITHOUT driving a new turn — answered through
  // the viewed connection id. The legacy free-text `pendingQuestion` path is
  // intentionally NOT hosted here: it is answered by sending a prompt, which a
  // read-only viewer deliberately cannot do.
  const prompts = blockingPrompts(conn)

  // The viewed connection's own live state for the activity timeline — this
  // view mounts inside another conversation's panel, whose pending approval
  // and answers are not this transcript's.
  const awaitingToolCallId = extractPermissionToolCallId(
    conn?.pendingPermission?.tool_call
  )
  const awaitingUser = prompts !== null
  const approvals = conn?.toolApprovals ?? EMPTY_TOOL_APPROVALS
  const activityLive = useMemo(
    () => ({ awaitingToolCallId, awaitingUser, approvals }),
    [awaitingToolCallId, awaitingUser, approvals]
  )

  // What the viewed connection has running beyond its turn. Listed, never
  // stopped: this is a read-only view of another session.
  const runsConnectionId = conn?.connectionId ?? null
  const runsAsyncTasks = conn?.asyncTasks
  const runsBackgroundTasks = conn?.backgroundTasks
  const runsDelegatedChildren = conn?.delegatedChildren
  const liveRuns = useMemo<LiveRunsSource | null>(
    () =>
      runsAsyncTasks && runsBackgroundTasks && runsDelegatedChildren
        ? {
            connectionId: runsConnectionId,
            asyncTasks: runsAsyncTasks,
            backgroundTasks: runsBackgroundTasks,
            delegatedChildren: runsDelegatedChildren,
            agentName: transcriptAgent
              ? getAgentLabel(transcriptAgent)
              : undefined,
          }
        : null,
    [
      runsConnectionId,
      runsAsyncTasks,
      runsBackgroundTasks,
      runsDelegatedChildren,
      transcriptAgent,
    ]
  )

  return (
    // Sized as a flex child: fills the host column's remaining height under
    // its header (h-full here would overflow by the header's height).
    <div className="flex min-h-0 flex-1 flex-col">
      {connectionId && prompts && (
        <ConnectionBlockingPrompts
          connectionId={connectionId}
          prompts={prompts}
          agentType={agentType}
          itemClassName="border-b border-border px-4 py-3"
        />
      )}
      {/* No padding of its own. `MessageListView` insets its own content —
          every virtualized row is wrapped in `mx-auto chat-row-w px-4` and the
          virtualizer adds 16px above the first row and below the last — so a
          padded wrapper here doubled it, and in a panel this narrow the two
          layers cost the transcript a visible chunk of its width. This is
          exactly how the main conversation panel mounts the same component. */}
      <div className="min-h-0 flex-1">
        <ActivityLiveProvider value={activityLive}>
          <MessageListView
            conversationId={conversationId}
            // The viewed connection's own cwd. A delegation child runs in a
            // scratch dir whose folder row this client may not have seen yet
            // (it is created closed, without a folder-change broadcast), so the
            // folder lookup would come up empty; `undefined` when there is no
            // live connection keeps that lookup as the fallback.
            imageRoot={conn?.workingDir ?? undefined}
            agentType={transcriptAgent ?? "claude_code"}
            // With no agent known, that default is a guess, and what it last
            // advertised in this folder says nothing about this transcript:
            // `[]` badges no command at all rather than another agent's.
            availableCommands={transcriptAgent ? conn?.availableCommands : []}
            connStatus={connStatus}
            isActive={false}
            detailLoading={detailLoading}
            detailError={error}
            acpLoadError={acpLoadError}
            hideEmptyState={false}
            userTurnHeader={userTurnHeader}
            liveRuns={liveRuns}
          />
        </ActivityLiveProvider>
      </div>
    </div>
  )
}
