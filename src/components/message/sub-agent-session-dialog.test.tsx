import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { SubAgentSessionDialog } from "./sub-agent-session-dialog"
import enMessages from "@/i18n/messages/en.json"
import type { ConnectionState } from "@/contexts/acp-connections-context"
import type { AgentRequest } from "@/lib/agent-contract"

// Runtime + ACP actions — recorded so the tests can assert the viewer binds
// the child's transcript, loads it, and drops it on close, without booting
// the real stores.
const mockRemoveConversation = vi.fn()
const mockRefetchDetail = vi.fn()
const mockGetSession = vi.fn()
const mockRespondToRequest = vi.fn<
  (connectionId: string, requestId: string, answer: unknown) => Promise<string>
>(async () => "applied")
// What the child conversation (99) has open.
let mockChildRequests: AgentRequest[] = []
const NO_REQUESTS: AgentRequest[] = []
// bindTranscriptView returns its unbind; hand back a spy so tests can assert
// both the binding and its release on close.
const mockUnbind = vi.fn()
const mockBindTranscriptView = vi.fn(() => mockUnbind)

vi.mock("@/stores/conversation-runtime-store", async () => {
  const actual = await vi.importActual<
    typeof import("@/stores/conversation-runtime-store")
  >("@/stores/conversation-runtime-store")
  return {
    ...actual,
    useConversationRuntimeActions: () => ({
      removeConversation: mockRemoveConversation,
      fetchDetail: vi.fn(),
      refetchDetail: mockRefetchDetail,
      // Members the body / list view may call but the binding doesn't.
      appendOptimisticTurn: vi.fn(),
      removeOptimisticTurn: vi.fn(),
      setExternalId: vi.fn(),
      setSyncState: vi.fn(),
      setPendingCleanup: vi.fn(),
      setAcpLoadError: vi.fn(),
      migrateConversation: vi.fn(),
      reset: vi.fn(),
    }),
    // Session reads flow through a `byConversationId` selector
    // (useConversationDetail); the transcript itself is the stubbed
    // MessageListView's to read.
    useConversationRuntimeStore: (selector: (s: unknown) => unknown) =>
      selector({
        byConversationId: { get: (id: number) => mockGetSession(id) },
        conversationIdByExternalId: { get: () => undefined },
      }),
  }
})

// Connection store — drives the child connection state subscription.
// Mutating `mockChildConnection` + calling `notifyStore()` simulates a STATE
// update from the connections reducer.
let mockChildConnection: ConnectionState | undefined = undefined
let storeCallbacks: Array<() => void> = []
function notifyStore() {
  for (const cb of storeCallbacks) cb()
}

vi.mock("@/contexts/acp-connections-context", async () => {
  const actual = await vi.importActual<
    typeof import("@/contexts/acp-connections-context")
  >("@/contexts/acp-connections-context")
  return {
    ...actual,
    useConnectionStore: () => ({
      subscribeKey: (_key: string, cb: () => void) => {
        storeCallbacks.push(cb)
        return () => {
          storeCallbacks = storeCallbacks.filter((c) => c !== cb)
        }
      },
      getConnection: () => mockChildConnection,
      getConnectPending: () => undefined,
      getConnectError: () => undefined,
      getActiveKey: () => null,
      subscribeActiveKey: () => () => {},
    }),
    useAcpActions: () => mockAcpActions,
  }
})

// One bundle, so the binding effect's `acpActions` dependency is as stable
// as the real context's.
const mockAcpActions = {
  bindTranscriptView: mockBindTranscriptView,
}

// The child conversation's open requests, read the way the request cards
// read them (`selectOpenRequests` on the runtime store), and answered through
// `respondToRequest`.
vi.mock("@/stores/conversation-runtime/selectors", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/stores/conversation-runtime/selectors")
  >()),
  selectOpenRequests: (_state: unknown, conversationId: number) =>
    conversationId === 99 ? mockChildRequests : NO_REQUESTS,
}))
vi.mock("@/lib/api/transcript", () => ({
  respondToRequest: (
    connectionId: string,
    requestId: string,
    answer: unknown
  ) => mockRespondToRequest(connectionId, requestId, answer),
}))

// PermissionDialog has its own dependency graph (CodeBlock,
// UnifiedDiffPreview…). Stub it to a sentinel button that forwards an answer
// so we can assert the dialog surfaces + routes the child's request.
vi.mock("@/components/chat/permission-dialog", () => ({
  PermissionDialog: ({
    request,
    onRespond,
  }: {
    request: { request_id: string; type: string } | null
    onRespond: (answer: unknown) => void
  }) =>
    request ? (
      <button
        data-testid="permission-dialog"
        data-type={request.type}
        onClick={() => onRespond({ type: "option", option_id: "approve" })}
      >
        permission for {request.request_id}
      </button>
    ) : null,
}))

// The question card owns RadioGroup/Checkbox/Tabs/Progress and its own
// answer-collection state. Stub it to a sentinel that forwards a canned
// answer so we can assert the dialog surfaces the live question and routes
// the answer through the CHILD connection id — the regression was that this
// card was never wired into the read-only viewer at all.
vi.mock("@/components/chat/ask-question-card", () => ({
  AskQuestionCard: () => null,
  QuestionRequestCard: ({
    request,
    onRespond,
  }: {
    request: { request_id: string }
    onRespond: (answer: unknown) => void | Promise<unknown>
  }) => (
    <button
      data-testid="ask-question-card"
      onClick={() => onRespond({ type: "answers", answers: [] })}
    >
      ask question {request.request_id}
    </button>
  ),
}))

// useConversationDetail drives the persisted-detail fetch. We don't need
// to exercise the real fetch — just expose a controlled `loading` flag so
// tests can step through the detail-load lifecycle.
let mockDetailState: {
  detail: null
  loading: boolean
  error: string | null
  acpLoadError: string | null
} = {
  detail: null,
  loading: false,
  error: null,
  acpLoadError: null,
}
vi.mock("@/hooks/use-conversation-detail", () => ({
  useConversationDetail: () => mockDetailState,
}))

// MessageListView pulls in the full runtime provider + virtualization
// stack. Stub it to a sentinel that records the props we care about,
// so the read-only-mode test can assert that no `onReload`/`onNewSession`/
// `sendSignal` are wired in.
vi.mock("@/components/message/message-list-view", () => ({
  MessageListView: (props: Record<string, unknown>) => (
    <div
      data-testid="message-list-view"
      data-conversation-id={String(props.conversationId)}
      data-is-active={String(props.isActive)}
      data-has-on-reload={String(props.onReload !== undefined)}
      data-has-on-new-session={String(props.onNewSession !== undefined)}
      data-has-send-signal={String(props.sendSignal !== undefined)}
      data-conn-status={
        props.connStatus === null || props.connStatus === undefined
          ? "null"
          : String(props.connStatus)
      }
      data-agent-type={String(props.agentType)}
      data-available-commands={
        props.availableCommands === undefined
          ? "undefined"
          : JSON.stringify(props.availableCommands)
      }
    />
  ),
}))

function renderWithIntl(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

function makeConnState(overrides: Partial<ConnectionState>): ConnectionState {
  return {
    connectionId: "c1",
    contextKey: "ck1",
    agentType: "codex",
    workingDir: null,
    status: "connected",
    promptCapabilities: { image: false, audio: false, embedded_context: false },
    supportsFork: false,
    supportsRewind: false,
    rewindsFiles: false,
    selectorsReady: true,
    sessionId: null,
    modes: null,
    configOptions: null,
    availableCommands: null,
    usage: null,
    promptSuggestion: null,
    remoteControl: null,
    claudeApiRetry: null,
    sessionFailures: [],
    toolApprovals: {},
    asyncTasks: [],
    error: null,
    errorLevel: "error",
    loadError: null,
    loadErrorCommand: null,
    lastAppliedSeq: 0,
    isDelegationChild: true,
    parentConnectionId: "p1",
    isViewer: false,
    pendingUserMessage: null,
    steeredMessageIds: [],
    configStale: false,
    configStaleKind: null,
    configStaleDismissed: false,
    backgroundOutstanding: 0,
    backgroundTasks: [],
    agentsAtWork: [],
    agentsMail: false,
    agentsAsks: false,
    hasPrompted: false,
    ...overrides,
  } as ConnectionState
}

const QUESTION: AgentRequest = {
  request_id: "q-1",
  response_route: "live",
  type: "question",
  questions: [
    {
      id: "qq-1",
      question: "Which DB?",
      header: "DB",
      multi_select: false,
      options: [
        { label: "Postgres", description: "" },
        { label: "SQLite", description: "" },
      ],
    },
  ],
}

describe("SubAgentSessionDialog", () => {
  beforeEach(() => {
    mockRemoveConversation.mockReset()
    mockRefetchDetail.mockReset()
    mockGetSession.mockReset()
    mockRespondToRequest.mockClear()
    mockChildRequests = NO_REQUESTS
    mockUnbind.mockReset()
    mockBindTranscriptView.mockClear()
    mockChildConnection = undefined
    storeCallbacks = []
    mockDetailState = {
      detail: null,
      loading: false,
      error: null,
      acpLoadError: null,
    }
  })

  it("renders nothing while closed — the body and binding stay dormant", () => {
    renderWithIntl(
      <SubAgentSessionDialog
        open={false}
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    expect(screen.queryByTestId("message-list-view")).not.toBeInTheDocument()
    expect(mockBindTranscriptView).not.toHaveBeenCalled()
    expect(mockRefetchDetail).not.toHaveBeenCalled()
    expect(mockRemoveConversation).not.toHaveBeenCalled()
  })

  it("surfaces the child's pending permission and routes the response through the child connection id", () => {
    mockChildConnection = makeConnState({})
    mockChildRequests = [
      {
        request_id: "req-7",
        response_route: "live",
        type: "approval",
        subject: "tool",
        title: "Run bash",
        options: [
          {
            option_id: "approve",
            label: "Approve",
            intent: { action: "allow", scope: "once" },
          },
        ],
      },
    ]
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    const dialog = screen.getByTestId("permission-dialog")
    expect(dialog).toHaveTextContent("permission for req-7")
    fireEvent.click(dialog)
    // Routed via the CHILD connection id (c1), not the parent.
    expect(mockRespondToRequest).toHaveBeenCalledWith("c1", "req-7", {
      type: "option",
      option_id: "approve",
    })
  })

  it("renders no permission dialog when the child has no open request", () => {
    mockChildConnection = makeConnState({})
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    expect(screen.queryByTestId("permission-dialog")).not.toBeInTheDocument()
  })

  it("surfaces the child's live ask_user_question and routes the answer through the child connection id", () => {
    mockChildConnection = makeConnState({})
    mockChildRequests = [QUESTION]
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    const card = screen.getByTestId("ask-question-card")
    expect(card).toHaveTextContent("ask question q-1")
    fireEvent.click(card)
    // Routed via the CHILD connection id (c1) and the request id, exactly
    // like the permission path — the backend resolves the child's parked tool.
    expect(mockRespondToRequest).toHaveBeenCalledWith("c1", "q-1", {
      type: "answers",
      answers: [],
    })
  })

  it("renders no ask-question card when the child has no open question", () => {
    mockChildConnection = makeConnState({})
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    expect(screen.queryByTestId("ask-question-card")).not.toBeInTheDocument()
  })

  it("offers only the decline card for an empty question set", () => {
    mockChildConnection = makeConnState({})
    mockChildRequests = [{ ...QUESTION, type: "question", questions: [] }]
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    expect(screen.queryByTestId("ask-question-card")).not.toBeInTheDocument()
    // A question set with nothing to ask reads as a request it can't show.
    expect(screen.getByTestId("permission-dialog")).toHaveAttribute(
      "data-type",
      "question"
    )
  })

  it("renders no ask-question card without a child connection id — there is no live connection to route an answer to", () => {
    mockChildConnection = makeConnState({})
    mockChildRequests = [QUESTION]
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId={null}
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    expect(screen.queryByTestId("ask-question-card")).not.toBeInTheDocument()
  })

  it("renders a strictly read-only MessageListView (no input/send/reload props)", () => {
    mockChildConnection = makeConnState({ status: "connected" })
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    const list = screen.getByTestId("message-list-view")
    // The body must not expose any user-driven entry point — no onReload,
    // no onNewSession, no sendSignal. The conversation panel uses these
    // to wire the input bar; their absence is the contract.
    expect(list).toHaveAttribute("data-has-on-reload", "false")
    expect(list).toHaveAttribute("data-has-on-new-session", "false")
    expect(list).toHaveAttribute("data-has-send-signal", "false")
    // isActive=false marks this as a passive embed, not the live active panel.
    expect(list).toHaveAttribute("data-is-active", "false")
    expect(list).toHaveAttribute("data-conversation-id", "99")
  })

  it("names the viewed connection's agent to the transcript when the host does not know it", () => {
    // Its commands, and what it last advertised in this folder, are that
    // agent's: a Claude default would badge another agent's record.
    mockChildConnection = makeConnState({ agentType: "codex" })
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: null,
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    const list = screen.getByTestId("message-list-view")
    expect(list).toHaveAttribute("data-agent-type", "codex")
    expect(list).toHaveAttribute("data-available-commands", "null")
  })

  it("badges no command at all when no agent is known, rather than a default's", () => {
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId={null}
        identity={{
          agentType: null,
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    const list = screen.getByTestId("message-list-view")
    expect(list).toHaveAttribute("data-agent-type", "claude_code")
    expect(list).toHaveAttribute("data-available-commands", "[]")
  })

  it("leaves a known agent's list unknown without a connection, so its remembered one stands in", () => {
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId={null}
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    const list = screen.getByTestId("message-list-view")
    expect(list).toHaveAttribute("data-agent-type", "codex")
    expect(list).toHaveAttribute("data-available-commands", "undefined")
  })

  it("binds the child connection's transcript into the child conversation while open, and releases only that on close", () => {
    mockChildConnection = makeConnState({ status: "prompting" })
    const { unmount } = renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    // The connection's snapshot and live events feed conversation 99's
    // runtime session — no hand-rolled live bridge.
    expect(mockBindTranscriptView).toHaveBeenCalledTimes(1)
    expect(mockBindTranscriptView).toHaveBeenCalledWith("c1", 99)
    expect(mockRefetchDetail).toHaveBeenCalledWith(99)

    // Closing the dialog (body unmount) releases the binding. The runtime
    // session stays: the parent's row or the assistant page may show the same
    // conversation, and its open requests with it.
    unmount()
    expect(mockUnbind).toHaveBeenCalledTimes(1)
    expect(mockRemoveConversation).not.toHaveBeenCalled()
  })

  it("keeps one binding across the child's turn settling — the transcript's own events carry the reply", () => {
    mockChildConnection = makeConnState({ status: "prompting" })
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    mockRefetchDetail.mockClear()

    // Child finishes the turn → status drops to connected. Nothing to
    // promote or re-read: the bound transcript already holds the reply.
    mockChildConnection = makeConnState({ status: "connected" })
    act(() => {
      notifyStore()
    })
    expect(mockBindTranscriptView).toHaveBeenCalledTimes(1)
    expect(mockUnbind).not.toHaveBeenCalled()
    expect(mockRefetchDetail).not.toHaveBeenCalled()
  })

  it("reads the history alone without a child connection", () => {
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId={null}
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    expect(mockBindTranscriptView).not.toHaveBeenCalled()
    expect(mockRefetchDetail).toHaveBeenCalledWith(99)
  })

  it("does not duplicate the task body or a 'Read-only' badge in the dialog header — the outer card already shows them", () => {
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    expect(
      screen.queryByText("check the failing tests")
    ).not.toBeInTheDocument()
    expect(screen.queryByText("Read-only")).not.toBeInTheDocument()
  })

  it("titles the drawer with the assistant the task ran as", () => {
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={() => {}}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: 3,
          assistantName: "Reviewer",
          botUid: null,
        }}
      />
    )
    // Not in the store: the name the delegation carried, then its agent.
    expect(screen.getByText("Reviewer")).toBeInTheDocument()
    expect(screen.getByText("· Codex")).toBeInTheDocument()
  })

  it("loads afresh on every open, binding again each time", () => {
    // First open: the body mounts, refetchDetail must fire even though no
    // session exists yet.
    const props = {
      open: true,
      onOpenChange: () => {},
      childConversationId: 99,
      childConnectionId: "c1",
      identity: {
        agentType: "codex" as const,
        assistantId: null,
        assistantName: null,
        botUid: null,
      },
    }
    const { unmount } = renderWithIntl(<SubAgentSessionDialog {...props} />)
    expect(mockRefetchDetail).toHaveBeenCalledWith(99)
    const firstCallCount = mockRefetchDetail.mock.calls.length

    // Close the dialog BEFORE any response has resolved: only the binding
    // goes.
    unmount()
    expect(mockUnbind).toHaveBeenCalledTimes(1)

    // Second open: body re-mounts. refetchDetail MUST fire again so the
    // session shows the latest state. The dialog disables
    // useConversationDetail's auto-fetch, so this refetch is the sole fetch
    // path.
    renderWithIntl(<SubAgentSessionDialog {...props} />)
    expect(mockRefetchDetail.mock.calls.length).toBeGreaterThan(firstCallCount)
    expect(mockRefetchDetail).toHaveBeenLastCalledWith(99)
    expect(mockBindTranscriptView).toHaveBeenCalledTimes(2)
  })

  it("invokes onOpenChange when the user closes the viewer via the close button", () => {
    const onOpenChange = vi.fn()
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={onOpenChange}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    // The Drawer's built-in close button is rendered with an accessible
    // "Close" label; clicking it should drive onOpenChange(false).
    const closeButton = screen.getByRole("button", { name: /close/i })
    fireEvent.click(closeButton)
    // Base UI hands the reason along as a second argument (Radix passed the
    // bare boolean). Asserted rather than waved past with `anything()`: the
    // drawer wrapper CANCELS ambient dismissals that were really meant for a
    // layer above it, so "the close button closes" is only proven by a close
    // that arrives as `close-press` — never as an outside press or Escape.
    expect(onOpenChange).toHaveBeenCalledWith(
      false,
      expect.objectContaining({ reason: "close-press" })
    )
  })

  it("closes on a browser back instead of letting it leave the page", async () => {
    // Start on an unmarked entry: earlier cases leave the drawer's entries
    // behind, and the open below would take a marked one over.
    window.history.replaceState(null, "")
    const onOpenChange = vi.fn()
    renderWithIntl(
      <SubAgentSessionDialog
        open
        onOpenChange={onOpenChange}
        childConversationId={99}
        childConnectionId="c1"
        identity={{
          agentType: "codex",
          assistantId: null,
          assistantName: null,
          botUid: null,
        }}
      />
    )
    await act(async () => {
      await new Promise<void>((resolve) => {
        // Bounded: without an entry of its own the back has nowhere to go
        // and no popstate ever arrives.
        const timer = setTimeout(resolve, 500)
        window.addEventListener(
          "popstate",
          () => {
            clearTimeout(timer)
            resolve()
          },
          { once: true }
        )
        window.history.back()
      })
    })
    expect(onOpenChange).toHaveBeenCalledTimes(1)
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })
})
