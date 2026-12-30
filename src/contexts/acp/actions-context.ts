"use client"

// Connection actions API (`AcpActionsValue`), its context and hook.

import { createContext, useContext } from "react"
import type { AgentInstanceId, GoalAction } from "@/lib/agent-contract"
import type { PromptRewindTarget, PromptSendWatch } from "@/lib/api"
import type { AgentType, PromptHandle, PromptInputBlock } from "@/lib/types"
import type { SessionFailureAction } from "@/lib/session-failures"

/** What became of an option pick. `false`: there is no connection any more, so
 *  nobody took it. `"later"`: nor did the agent, as it takes it between turns
 *  only and one has just begun; asked again after that, it does.
 *  `"replaced"`: the option was picked again meanwhile, and that one counts. */
export type PickTaken = boolean | "later" | "replaced"

// ── Actions context (unchanged interface) ──

export interface AcpActionsValue {
  connect(
    contextKey: string,
    agentType: AgentType,
    workingDir?: string,
    sessionId?: string,
    conversationId?: number,
    /** The source picked by hand for a draft; omitted, one is picked by the
     *  rules. Ignored with a `conversationId`: that one's row names it. */
    agentInstance?: AgentInstanceId
  ): Promise<void>
  /**
   * Release the connection for `contextKey`. The LOCAL entry always goes away
   * — a stranded one would make the next `connect()` take its "already
   * connected" fast path onto a session that may be dead.
   *
   * Resolves `true` when the backend teardown is confirmed (including a
   * connection that was already gone), `false` when it failed for any other
   * reason and the agent process may still be alive. Callers that report a
   * restart to the user gate on it; fire-and-forget teardowns ignore it.
   */
  disconnect(contextKey: string, onlyIfIdle?: boolean): Promise<boolean>
  /**
   * Release a connection whose SURFACE went away on its own (a preview tab
   * replaced by the next single-click in the sidebar) — never a user-intent
   * teardown. Disconnects viewers and idle owners; a busy owner (prompting
   * turn, or unresolved background tasks) is left running for the idle sweep,
   * because `acpDisconnect` kills the agent CLI mid-turn and the agent records
   * that as an interrupted request. Use `disconnect` when the user asked to
   * stop.
   */
  disconnectIfIdle(contextKey: string): Promise<void>
  disconnectAll(): Promise<void>
  sendPrompt(
    contextKey: string,
    blocks: PromptInputBlock[],
    opts?: {
      folderId?: number | null
      conversationId?: number | null
      clientMessageId?: string | null
      rewind?: PromptRewindTarget | null
      /** A held prompt (plan §7.3): the backend sends what it holds for this
       *  handle; `blocks` are not sent. Never with `rewind`. */
      promptHandle?: PromptHandle | null
      /** The message continues a turn that Codeg's closing cut off: it goes
       *  out only if nobody has continued it yet. */
      continuesCutOff?: boolean
      /** The agent the message takes its conversation to, when that is another
       *  one than it is on. It then goes out by the conversation alone where
       *  nothing is connected, as the agent before may not start any more. */
      goesTo?: AgentType | null
      /** With `goesTo`: the folder the conversation works in, for the
       *  connection it gets there. */
      workingDir?: string
      /** Called right before the prompt goes to the backend (after the
       *  selector changes it waits for): from then on a stop reaches its
       *  admission. Not called when nothing is sent. */
      onDispatch?: () => void
      watch?: PromptSendWatch
    }
  ): Promise<boolean>
  setMode(contextKey: string, modeId: string): Promise<void>
  /**
   * Apply a config option pick. `saveAsDefault` also records it as the
   * new-conversation default — only an explicit pick in a DRAFT does that
   * (codeg#1179); a pick in an existing conversation is persisted on its row
   * by the backend and never touches the default. Resolves to whether it was
   * taken ({@link PickTaken}); one the agent refuses goes back to what it was.
   */
  setConfigOption(
    contextKey: string,
    configId: string,
    valueId: string,
    opts?: { saveAsDefault?: boolean }
  ): Promise<PickTaken>
  /**
   * Record the composer's pending mode pick for a persisted conversation
   * (optimistic; rolled back when the backend refuses or vetoes it).
   * `initial` = a draft's one-time hand-over at its first send. Resolves to
   * whether the backend applied it.
   */
  setComposerMode(
    contextKey: string,
    modeId: string | null,
    opts?: { initial?: boolean }
  ): Promise<boolean>
  /** Lock the selectors at `contextKey` for a draft's first send. Returns
   *  the token `releaseFirstSend` needs. */
  beginFirstSend(contextKey: string): number
  /** Release a first-send lock. Idempotent and token-specific: a stale token
   *  never unlocks a newer attempt. */
  releaseFirstSend(contextKey: string, token: number): void
  cancel(contextKey: string): Promise<void>
  /** Pause, resume or clear the goal of the session on `connectionId`. Nothing
   *  happens once the key is on another connection, whose goal is another. */
  goalControl(
    contextKey: string,
    connectionId: string,
    action: GoalAction
  ): Promise<void>
  setActiveKey(key: string | null): void
  /**
   * Give the active key back — but only while it is still `key`. A view that
   * claimed it (`setActiveKey`) calls this when it goes away for good: left
   * claimed, the keepalive would keep touching that connection and the idle
   * sweep would keep skipping it, so the busy owner a closed tab leaves running
   * would never be reclaimed once its work settles. Compare-and-clear, so a
   * view that already took over the key keeps it.
   */
  releaseActiveKey(key: string): void
  touchActivity(contextKey: string): void
  registerOpenTabKeys(keys: Set<string>): void
  /**
   * Same promise as `registerOpenTabKeys`, for surfaces that aren't tabs: while
   * a key is registered, the idle sweep won't reclaim its connection and the
   * backend keepalive keeps touching it. `source` namespaces the set so
   * registrars don't overwrite each other; an empty set unregisters.
   */
  registerLiveSurfaceKeys(source: string, keys: Set<string>): void
  /**
   * Show this contextKey's connection transcript in runtime conversation
   * `conversationId`: its snapshot loads into that conversation and the
   * connection's `agent://event` envelopes apply on top. Called by the view
   * showing the conversation; a key no view binds falls back to the
   * conversation its `connect()` was given (a delegated child's key, its
   * own conversation). Each call is its own binding: the returned release
   * fn (idempotent) drops this one only, so two views bound to the same key
   * and conversation — a tab and a sub-agent dialog — release independently.
   * While any binding holds the conversation the runtime store keeps it
   * (`holdRuntimeSession`): a view closing calls its release, and a
   * `removeConversation` meanwhile waits for the last one.
   */
  bindTranscriptView(contextKey: string, conversationId: number): () => void
  /**
   * Clear `loadError` (and its `loadErrorCommand`) set by a `session/load`
   * failure so the next auto-connect attempt isn't gated by stale failure
   * state. Wired to the Reload button in the conversation detail panel.
   */
  clearAcpLoadError(contextKey: string): void
  /**
   * Register a delegation-spawned child connection so its acp://event stream
   * lands in the reducer. The child connection is already alive on the backend
   * — this is a frontend-only attach. Idempotent on connectionId.
   *
   * Routing:
   *   * Tauri: registers the connectionId in the global event router
   *     and drains any envelopes that arrived before registration.
   *   * Web/remote: opens a per-connection WS attach so the snapshot +
   *     replay + live events arrive on a dedicated stream.
   */
  attachDelegationChild(args: {
    connectionId: string
    parentConnectionId: string
    parentToolUseId: string
    agentType: AgentType
    /**
     * Backfill the in-flight turn from a session snapshot before routing
     * live events. Required when attaching MID-TURN, which the desktop
     * firehose cannot serve on its own: `acp://event` only carries FUTURE
     * events, so without a snapshot the viewer misses everything the turn
     * already reported and its status stays `connected` instead of
     * `prompting` (no streaming affordance). A
     * delegation child attached on its live `delegation_started` — before the
     * child's first event — leaves this off; one re-seeded from the parent's
     * snapshot (`seedDelegationsFromSnapshot`) is mid-turn and sets it. No
     * effect on web/remote: the attach protocol always opens with a snapshot.
     */
    hydrate?: boolean
  }): void
  /**
   * Tear down a previously-attached delegation child. Releases the
   * synthetic ConnectionState and any per-connection WS attach. Does
   * NOT call acpDisconnect — the broker owns the child's backend
   * lifecycle. No-op when the child isn't attached.
   */
  detachDelegationChild(connectionId: string): void
  /**
   * Restart the session at `contextKey` so it picks up the latest agent/model
   * settings: disconnect the running process, then reconnect with the same
   * `sessionId` (the agent resumes the conversation — history is preserved).
   * The freshly spawned process reads current config, so its recomputed
   * fingerprint matches and `configStale` clears. Wired to the "restart to
   * apply" banner button. Returns `true` if it actually restarted, `false` if
   * it was a no-op (no connection, or a viewer / delegation child that doesn't
   * own the backend process) — callers gate their "applied" confirmation on it.
   */
  reapplyConfig(contextKey: string): Promise<boolean>
  /**
   * User-driven reconnect for the composer's connection-status popover, usable
   * in ANY state — unlike `reapplyConfig`, which only restarts a live owner.
   *
   *   * live owner  → disconnect + connect (a restart; a prompting turn dies
   *     with the agent CLI, which is why the popover warns before offering it)
   *   * viewer      → detach + re-run discovery, so it re-attaches (or spawns
   *     its own agent if the previous owner is gone). Never `acpDisconnect`s.
   *   * no entry    → connect with the params `connect()` last recorded for
   *     this key, which is what makes the button work from `disconnected` /
   *     `error`, where the store holds nothing at all.
   *
   * Returns `false` on a no-op: a delegation child (broker-owned) or a key we
   * have no params for (never connected in this session).
   */
  reconnect(contextKey: string): Promise<boolean>
  /**
   * The params `reconnect(contextKey)` would use, or `null` when it would be a
   * no-op. Lets the status popover name the agent and enable its button while
   * NO connection exists. Non-reactive by design — the values only change when
   * `connect()` runs, which also notifies the store.
   */
  getReconnectInfo(contextKey: string): {
    agentType: AgentType
    workingDir: string | null
    sessionId: string | null
  } | null
  /**
   * Dismiss the "restart to apply" banner for the current drift WITHOUT
   * restarting (client-local; the underlying `configStale` is untouched). A
   * subsequent settings change re-shows it. Wired to the banner's X button.
   */
  dismissConfigStale(contextKey: string): void
  /**
   * Close AIR retry-incident strips (client-local, like `dismissConfigStale`)
   * — one call per strip, carrying every record that strip stood for. The
   * records stay in the table as their revision watermarks, so this silences
   * only what was on screen: a failure that is still real re-arms via a higher
   * revision. Unlike the recovery actions this is NOT gated on owning the
   * session — a viewer dismissing a strip only edits its own projection.
   */
  dismissSessionFailures(contextKey: string, ids: string[]): void
  /**
   * Answer the recovery buttons that need the conversation view itself — a
   * failure notification's "retry" (re-send the last prompt) and "new
   * session". The view that owns `contextKey`'s session registers while it is
   * mounted; a notification only offers those buttons while one is, and a
   * click after it unmounted does nothing. Returns the unregister function.
   */
  registerSessionFailureActions(
    contextKey: string,
    handler: (action: SessionFailureAction) => void
  ): () => void
}

export const AcpActionsContext = createContext<AcpActionsValue | null>(null)

export function useAcpActions(): AcpActionsValue {
  const ctx = useContext(AcpActionsContext)
  if (!ctx) {
    throw new Error("useAcpActions must be used within AcpConnectionsProvider")
  }
  return ctx
}
