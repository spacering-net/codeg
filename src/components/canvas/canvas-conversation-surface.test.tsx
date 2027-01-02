/**
 * A draft card's agent picker stays usable while the card connects, and
 * `connect()` tears the previous agent's connection down only once the new
 * pick starts to connect. Until then — and for good when the pick can't
 * connect at all (not installed) — the connection under the card's key still
 * belongs to the agent the user just left, often already `connected`.
 *
 * These pin what the card shows and does in that state: the composer must not
 * offer the old agent's session as the picked one's (its status, its mode and
 * config chips, its commands), a send must not reach it, and a mode change must
 * not file the old agent's mode list under the new agent's saved preference.
 * The heavy children (shell, transcript) are stubbed; the card's own
 * wiring is real.
 */
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import type { ContinueCutOff } from "@/components/chat/cut-off-turn"
import type { ComposerAgentPicker } from "@/components/chat/settings-agent-rail"
import type {
  AcpAgentInfo,
  DbConversationSummary,
  FolderDetail,
  PromptDraft,
  SessionConfigOptionInfo,
} from "@/lib/types"

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

const shell = vi.hoisted(() => ({
  props: null as Record<string, unknown> | null,
}))
vi.mock("@/components/chat/conversation-shell", () => ({
  ConversationShell: (props: Record<string, unknown>) => {
    shell.props = props
    return <>{props.children as React.ReactNode}</>
  },
}))

const transcript = vi.hoisted(() => ({
  props: null as Record<string, unknown> | null,
}))
vi.mock("@/components/message/message-list-view", () => ({
  MessageListView: (props: Record<string, unknown>) => {
    transcript.props = props
    return null
  },
}))

vi.mock("@/contexts/acp-connections-context", () => {
  // One identity for the card's whole life, like the real provider's actions:
  // the transcript-view binding effect depends on it.
  const actions = {
    bindTranscriptView: () => () => {},
    dismissSessionFailures: vi.fn(),
  }
  return { useAcpActions: () => actions }
})

const lifecycle = vi.hoisted(() => ({
  conn: {} as Record<string, unknown>,
  /** What the card last asked of its connection. */
  options: null as { agentType: string; isActive: boolean } | null,
  handleSend: vi.fn(),
  handleSetConfigOption: vi.fn(async () => true),
}))
vi.mock("@/hooks/use-connection-lifecycle", () => ({
  useConnectionLifecycle: (options: {
    agentType: string
    isActive: boolean
  }) => {
    lifecycle.options = options
    return {
      conn: lifecycle.conn,
      selectorsPending: false,
      selectorsLoading: false,
      autoConnectError: null,
      handleFocus: vi.fn(),
      handleSend: lifecycle.handleSend,
      handleSetConfigOption: lifecycle.handleSetConfigOption,
      handleCancel: vi.fn(),
    }
  },
}))

vi.mock("@/hooks/use-conversation-detail", () => ({
  useConversationDetail: () => ({
    detail: null,
    loading: false,
    error: null,
    acpLoadError: null,
  }),
}))

const registry = vi.hoisted(() => ({ agents: [] as AcpAgentInfo[] }))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: registry.agents,
    fresh: true,
    refresh: vi.fn(),
  }),
}))

const found = vi.hoisted(() => ({
  snapshots: [] as ReadinessSnapshot[],
  changed: null as ((snapshot: ReadinessSnapshot) => void) | null,
  refresh: vi.fn(),
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  listAgentReadiness: async () => found.snapshots,
  refreshAgentReadiness: found.refresh,
  subscribeAgentReadiness: (
    listener: (snapshot: ReadinessSnapshot) => void
  ) => {
    found.changed = listener
    return () => {}
  },
}))

const api = vi.hoisted(() => ({
  acpStopAsyncTask: vi.fn(),
  createChatConversation: vi.fn(),
  createConversation: vi.fn(),
  createChatDir: vi.fn(),
  acpListAgentRuntimeSkills: vi.fn(async () => ({
    supported: true,
    message: null,
    locations: [],
    skills: [],
  })),
}))
vi.mock("@/lib/api", () => api)

const sources = vi.hoisted(() => ({ codexWork: "on" as "on" | "off" }))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(async () =>
    testKinds(
      testSource("codex"),
      testSource("codex@work", "Work", {
        enabled: sources.codexWork === "on",
      })
    )
  ),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(() => Promise.resolve(() => {})),
  onTransportReconnect: () => null,
}))

const stops = vi.hoisted(() => ({ stop: null as ConversationStop | null }))
vi.mock("@/lib/api/conversation-stop", () => ({
  getConversationStop: async () => stops.stop,
  listConversationStops: async () => [],
  answerStop: vi.fn(),
}))
// What they say and do is tested beside them.
vi.mock("@/components/chat/stop-card", () => ({
  ConversationStopCard: () => null,
  UnsettledMessageCard: () => null,
}))
vi.mock("@/components/chat/source-menu/use-agent-to-set-up", () => ({
  useAgentToSetUp: () => ({ ready: false, missing: null, dialogs: null }),
}))
const agents = vi.hoisted(() => ({
  /** `null`: it can't be read. */
  source: null as ConversationSource | null,
  options: { agents: [] } as AgentSwitchOptions | Promise<AgentSwitchOptions>,
  switchSource: vi.fn(),
}))
vi.mock("@/lib/api/conversation-source", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/conversation-source")>()),
  getConversationSource: async () => {
    if (agents.source === null) throw new Error("no backend")
    return agents.source
  },
  getAgentSwitchOptions: async () => agents.options,
  switchSource: agents.switchSource,
}))
const needed = vi.hoisted(() => ({
  options: null as {
    agentType: string
    enabled: boolean
    ready: boolean
  } | null,
  onSendHeld: undefined as (() => void) | undefined,
}))
vi.mock("@/components/chat/source-needed", () => ({
  useSourceNeeded: (options: {
    agentType: string
    enabled: boolean
    ready: boolean
  }) => {
    needed.options = options
    return { card: null, dialogs: null, onSendHeld: needed.onSendHeld }
  },
}))

// Tested on its own (composer-readiness.test.tsx): what it says is all the
// card needs from it.
const readiness = vi.hoisted(() => ({ blocked: false, agentMissing: false }))
vi.mock("@/components/chat/composer/composer-readiness", () => ({
  useComposerReadiness: () => ({
    notice: null,
    dialogs: null,
    blocked: readiness.blocked,
    agentMissing: readiness.agentMissing,
    guided: false,
    signInForModels: undefined,
  }),
  useComposerTrustNotice: () => null,
}))

vi.mock("@/lib/notify", () => ({ notify: vi.fn() }))

const prefs = vi.hoisted(() => ({
  getSavedModeId: vi.fn((): string | null => null),
  getSavedPrefsForConnect: vi.fn(() => ({})),
  hasConnectSelection: vi.fn(() => false),
  saveConfigPreference: vi.fn(),
  saveModePreference: vi.fn(),
}))
vi.mock("@/lib/selector-prefs-storage", () => prefs)

import {
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import {
  testKinds,
  testSource,
} from "@/components/agents/source-picker/test-fixtures"
import { CanvasConversationSurface } from "@/components/canvas/canvas-conversation-surface"
import { resetAgentAvailability } from "@/hooks/use-agent-availability"
import type {
  AgentSwitchOptions,
  ConversationSource,
  ConversationStop,
  NextPick,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import {
  rememberAgentOptions,
  resetKnownAgentOptionsForTest,
} from "@/lib/known-agent-options"
import { notify } from "@/lib/notify"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import {
  resetConversationRuntimeStore,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { selectTimelineView } from "@/stores/conversation-runtime/selectors"
import { resetConversationSourcesForTest } from "@/stores/conversation-source-store"
import { resetConversationStopsForTest } from "@/stores/conversation-stops-store"
import {
  resetDraftSourcesForTest,
  setDraftSource,
} from "@/stores/draft-sources-store"
import { resetHeldPicksForTest } from "@/stores/held-picks-store"
import { refreshSources } from "@/stores/sources-store"
import {
  addUnsentPrompt,
  removeUnsentPrompt,
  resetUnsentPrompts,
  selectUnsent,
  useUnsentPromptsStore,
  type UnsentPrompt,
} from "@/stores/unsent-prompts-store"

const timelineOf = (conversationId: number) =>
  selectTimelineView(useConversationRuntimeStore.getState(), conversationId)

const CLAUDE_MODES = {
  current_mode_id: "default",
  available_modes: [
    { id: "default", name: "Default" },
    { id: "plan", name: "Plan" },
  ],
}
const CLAUDE_CONFIG = [
  modelOption("sonnet", [{ value: "sonnet", name: "Sonnet" }]),
]
const CODEX_MODES = {
  current_mode_id: "auto",
  available_modes: [{ id: "auto", name: "Auto" }],
}
const CODEX_MODELS = [
  { value: "gpt-5.5", name: "GPT-5.5" },
  { value: "gpt-5.4", name: "GPT-5.4" },
]
const CODEX_CONFIG = [modelOption("gpt-5.5", CODEX_MODELS)]

function modelOption(
  current: string,
  options: { value: string; name: string }[]
): SessionConfigOptionInfo {
  return {
    id: "model",
    name: "Model",
    category: "model",
    kind: { type: "select", current_value: current, options, groups: [] },
  }
}

/** As a device that has used Codex remembers it. */
function rememberCodex() {
  rememberAgentOptions(
    "codex",
    "codex",
    { modes: CODEX_MODES.available_modes, options: CODEX_CONFIG },
    {
      folder: "/tmp/proj",
      values: { mode: "auto", options: { model: "gpt-5.5" } },
    }
  )
}

function agent(
  agentType: string,
  installedVersion: string | null
): AcpAgentInfo {
  return {
    agent_type: agentType,
    enabled: true,
    available: true,
    installed_version: installedVersion,
  } as unknown as AcpAgentInfo
}

function connection(agentType: string, status: string) {
  return {
    connectionId: `${agentType}-conn`,
    agentType,
    status,
    selectorsReady: status !== "connecting",
    sessionId: `${agentType}-session`,
    modes: agentType === "claude_code" ? CLAUDE_MODES : null,
    configOptions: agentType === "claude_code" ? CLAUDE_CONFIG : null,
    availableCommands:
      agentType === "claude_code" ? [{ name: "review", description: "" }] : [],
    composerModeId: null,
    selectorsLocked: false,
    beginFirstSend: () => 1,
    releaseFirstSend: () => {},
    setComposerMode: () => Promise.resolve(true),
  }
}

/** What the card hands its composer to switch agents with. */
function agentPicker() {
  return shell.props?.agentPicker as ComposerAgentPicker | undefined
}

function draftCard(onAgentTypeChange = vi.fn()) {
  return (
    <CanvasConversationSurface
      contextKey="canvas-draft-1"
      conversationId={null}
      agentType="codex"
      onAgentTypeChange={onAgentTypeChange}
      draftTarget={{ kind: "folder", folderId: 7, workingDir: "/tmp/proj" }}
      isActive
    />
  )
}

function renderDraftCard(onAgentTypeChange = vi.fn()) {
  return render(draftCard(onAgentTypeChange))
}

const draft: PromptDraft = {
  blocks: [{ type: "text", text: "hello" }],
  displayText: "hello",
}

beforeEach(() => {
  readiness.blocked = false
  readiness.agentMissing = false
  needed.onSendHeld = undefined
  stops.stop = null
  agents.source = null
  found.snapshots = []
  resetAgentAvailability()
  resetConversationSourcesForTest()
  resetConversationStopsForTest()
  resetDraftSourcesForTest()
  resetHeldPicksForTest()
  localStorage.clear()
  resetKnownAgentOptionsForTest()
  resetUnsentPrompts()
})

describe("a draft card whose connection still belongs to the previous agent", () => {
  beforeEach(() => {
    shell.props = null
    registry.agents = [agent("claude_code", "1.0.0"), agent("codex", "2.0.0")]
    lifecycle.handleSend.mockReset()
    api.createConversation.mockReset()
    api.createChatConversation.mockReset()
    prefs.saveModePreference.mockReset()
    prefs.saveConfigPreference.mockReset()
    lifecycle.handleSetConfigOption.mockClear()
  })
  afterEach(() => cleanup())

  it("keeps the picker usable while the draft is still connecting", () => {
    lifecycle.conn = connection("codex", "connecting")
    renderDraftCard()
    expect(agentPicker()?.locked).toBe(false)
  })

  it("only shows the agent of a draft whose host fixes it", () => {
    lifecycle.conn = connection("codex", "connected")
    render(
      <CanvasConversationSurface
        contextKey="canvas-draft-1"
        conversationId={null}
        agentType="codex"
        draftTarget={{ kind: "folder", folderId: 7, workingDir: "/tmp/proj" }}
        isActive
      />
    )
    expect(agentPicker()?.locked).toBe(true)
  })

  it("says in the agent settings that the picked agent is not installed", async () => {
    found.snapshots = [notInstalled("codex")]
    lifecycle.conn = connection("claude_code", "connected")
    renderDraftCard()
    await act(async () => {})
    expect(agentPicker()?.error).toBe("agentNotInstalled")
    // And nothing tries to connect to it.
    expect(lifecycle.options?.isActive).toBe(false)
  })

  it("connects once an agent installed elsewhere is found, coming back to it", async () => {
    found.snapshots = [notInstalled("codex")]
    found.refresh.mockReset().mockImplementation(async () => {
      found.changed?.(ready("codex"))
      return []
    })
    lifecycle.conn = connection("codex", "disconnected")
    renderDraftCard()
    await act(async () => {})
    expect(lifecycle.options?.isActive).toBe(false)

    await act(async () => void window.dispatchEvent(new Event("focus")))
    expect(found.refresh).toHaveBeenCalledExactlyOnceWith("codex")
    expect(lifecycle.options?.isActive).toBe(true)
    expect(agentPicker()?.error).toBeNull()
  })

  it("connects to an agent that was found without a version", async () => {
    registry.agents = [agent("claude_code", "1.0.0"), agent("codex", null)]
    lifecycle.conn = connection("codex", "connecting")
    renderDraftCard()
    await act(async () => {})
    expect(agentPicker()?.error).toBeNull()
    expect(lifecycle.options?.isActive).toBe(true)
  })

  it("lets the server answer for the agent of a conversation there is", async () => {
    found.snapshots = [notInstalled("codex")]
    lifecycle.conn = connection("codex", "disconnected")
    render(
      <CanvasConversationSurface
        contextKey="canvas-1"
        conversationId={12}
        agentType="codex"
        draftTarget={{ kind: "folder", folderId: 7, workingDir: "/tmp/proj" }}
        isActive
      />
    )
    await act(async () => {})
    expect(lifecycle.options?.isActive).toBe(true)
  })

  it("tells the picker when no agent is enabled at all", () => {
    registry.agents = [{ ...agent("codex", "2.0.0"), enabled: false }]
    lifecycle.conn = connection("codex", "disconnected")
    renderDraftCard()
    expect(agentPicker()?.noneEnabled).toBe(true)
    expect(agentPicker()?.error).toBe("noEnabledAgents")
  })

  it("moves a draft off an agent this device does not offer", () => {
    registry.agents = [agent("claude_code", "1.0.0")]
    lifecycle.conn = connection("codex", "disconnected")
    const onAgentTypeChange = vi.fn()
    renderDraftCard(onAgentTypeChange)
    expect(onAgentTypeChange).toHaveBeenCalledWith("claude_code")
  })

  it("shows the picked agent's own session once it is the one connected", () => {
    lifecycle.conn = { ...connection("codex", "connected"), modes: CODEX_MODES }
    renderDraftCard()
    expect(shell.props?.status).toBe("connected")
    expect(shell.props?.modes).toEqual(CODEX_MODES.available_modes)
  })

  it("presents the switch as still connecting, with the picked agent's chips", () => {
    // Codex is installed, so its connect is on its way and will replace this.
    rememberCodex()
    lifecycle.conn = connection("claude_code", "connected")
    renderDraftCard()

    expect(shell.props?.status).toBe("connecting")
    expect(shell.props?.modes).toEqual(CODEX_MODES.available_modes)
    expect(shell.props?.selectedModeId).toBe("auto")
    expect(shell.props?.availableCommands).toEqual([])
    // Codex's own list, not Claude's, and nothing to wait for.
    expect(shell.props?.configOptions).toEqual(CODEX_CONFIG)
    expect(shell.props?.configOptionsLoading).toBe(false)

    // A pick shows at once and becomes the new-conversation default; Claude's
    // connection never hears of it.
    const onConfig = shell.props?.onConfigOptionChange as (
      configId: string,
      valueId: string
    ) => void
    act(() => onConfig("model", "gpt-5.4"))
    expect(shell.props?.configOptions).toEqual([
      modelOption("gpt-5.4", CODEX_MODELS),
    ])
    expect(prefs.saveConfigPreference).toHaveBeenCalledWith(
      "codex",
      "model",
      "gpt-5.4"
    )
    expect(lifecycle.handleSetConfigOption).not.toHaveBeenCalled()
  })

  it("sets what was picked meanwhile before it takes a message", async () => {
    rememberCodex()
    lifecycle.conn = connection("codex", "connecting")
    const card = render(draftCard())
    await act(async () => {})
    const onConfig = shell.props?.onConfigOptionChange as (
      configId: string,
      valueId: string
    ) => void
    act(() => onConfig("model", "gpt-5.4"))

    lifecycle.conn = {
      ...connection("codex", "connected"),
      configOptions: CODEX_CONFIG,
    }
    let taken: (value: boolean) => void = () => {}
    lifecycle.handleSetConfigOption.mockImplementationOnce(
      () => new Promise((resolve) => (taken = resolve))
    )
    act(() => card.rerender(draftCard()))
    expect(lifecycle.handleSetConfigOption).toHaveBeenCalledExactlyOnceWith(
      "model",
      "gpt-5.4"
    )
    expect(shell.props?.selectorsLoading).toBe(true)

    await act(async () => taken(true))
    expect(shell.props?.selectorsLoading).toBe(false)
  })

  it("reads as disconnected when the picked agent is not installed", async () => {
    // Codex is never connected to, which would tear Claude's connection down:
    // that one stays here, live, for as long as Codex is selected.
    found.snapshots = [notInstalled("codex")]
    lifecycle.conn = connection("claude_code", "connected")
    renderDraftCard()
    await act(async () => {})
    expect(shell.props?.status).toBe("disconnected")
  })

  it("sends on the connection it has, though the agent is reported missing", async () => {
    let created: (id: number) => void = () => {}
    api.createConversation.mockReturnValue(
      new Promise<number>((resolve) => {
        created = resolve
      })
    )
    found.snapshots = [notInstalled("codex")]
    lifecycle.conn = connection("codex", "connected")
    renderDraftCard()
    await act(async () => {})
    expect(lifecycle.options?.isActive).toBe(false)
    expect(shell.props?.status).toBe("connected")
    expect(shell.props?.selectorsLoading).toBe(false)

    const send = async () => {
      const onSend = shell.props?.onSend as (draft: PromptDraft) => unknown
      let answer: unknown
      await act(async () => {
        answer = onSend(draft)
      })
      return answer
    }
    expect(await send()).not.toBe(false)
    // Until its row is there, another one is not taken, and Send says so.
    expect(shell.props?.selectorsLoading).toBe(true)
    expect(await send()).toBe(false)

    await act(async () => created(43))
    expect(api.createConversation).toHaveBeenCalledTimes(1)
    expect(lifecycle.handleSend).toHaveBeenCalledTimes(1)
    expect(shell.props?.selectorsLoading).toBe(false)
  })

  it("does not send to the previous agent or file a conversation for it", async () => {
    found.snapshots = [notInstalled("codex")]
    lifecycle.conn = connection("claude_code", "connected")
    renderDraftCard()
    await act(async () => {})

    const onSend = shell.props?.onSend as (draft: PromptDraft) => unknown
    let answer: unknown
    await act(async () => {
      answer = onSend(draft)
    })

    // Not taken: the composer keeps it.
    expect(answer).toBe(false)
    expect(api.createConversation).not.toHaveBeenCalled()
    expect(api.createChatConversation).not.toHaveBeenCalled()
    expect(lifecycle.handleSend).not.toHaveBeenCalled()
  })

  it("does not save the previous agent's modes as the picked agent's preference", () => {
    lifecycle.conn = connection("claude_code", "connected")
    renderDraftCard()

    const onModeChange = shell.props?.onModeChange as (id: string) => void
    act(() => onModeChange("plan"))

    expect(prefs.saveModePreference).not.toHaveBeenCalled()
  })

  it("still sends once the connection is the picked agent's", async () => {
    api.createConversation.mockResolvedValue(42)
    lifecycle.conn = connection("codex", "connected")
    renderDraftCard()

    const onSend = shell.props?.onSend as (draft: PromptDraft) => void
    await act(async () => {
      onSend(draft)
    })

    expect(api.createConversation).toHaveBeenCalledWith(
      7,
      "codex",
      "hello",
      undefined
    )
    expect(lifecycle.handleSend).toHaveBeenCalledTimes(1)
  })
})

describe("a draft card on a picked source", () => {
  beforeEach(() => {
    shell.props = null
    registry.agents = [agent("codex", "2.0.0")]
    lifecycle.handleSend.mockReset()
    api.createConversation.mockReset().mockResolvedValue(42)
    api.createChatConversation
      .mockReset()
      .mockResolvedValue({ conversationId: 42, folderId: 9 })
    api.createChatDir.mockReset().mockResolvedValue({ path: "/tmp/chat" })
    resetConversationRuntimeStore()
    setDraftSource("canvas-draft-1", "codex@work")
    lifecycle.conn = {
      ...connection("codex", "connected"),
      agentInstance: "codex@work",
    }
  })
  afterEach(() => cleanup())

  async function send() {
    const onSend = shell.props?.onSend as (draft: PromptDraft) => void
    await act(async () => {
      onSend(draft)
    })
  }

  it("names it on the row its first message creates", async () => {
    renderDraftCard()
    await send()
    expect(api.createConversation).toHaveBeenCalledWith(
      7,
      "codex",
      "hello",
      "codex@work"
    )
  })

  it("hands it to a host that creates the row itself", async () => {
    const createDraftConversation = vi
      .fn()
      .mockResolvedValue({ conversationId: 42, folderId: 7 })
    render(
      <CanvasConversationSurface
        contextKey="canvas-draft-1"
        conversationId={null}
        agentType="codex"
        draftTarget={{ kind: "folder", folderId: 7, workingDir: "/tmp/proj" }}
        createDraftConversation={createDraftConversation}
        isActive
      />
    )
    await send()
    expect(createDraftConversation).toHaveBeenCalledWith(
      "codex",
      "hello",
      "codex@work"
    )
    expect(api.createConversation).not.toHaveBeenCalled()
  })

  it("names it on a chat's row too", async () => {
    render(
      <CanvasConversationSurface
        contextKey="canvas-draft-1"
        conversationId={null}
        agentType="codex"
        draftTarget={{ kind: "chat" }}
        isActive
      />
    )
    await act(async () => {})
    await send()
    expect(api.createChatConversation).toHaveBeenCalledTimes(1)
    expect(api.createChatConversation.mock.calls[0]?.[3]).toBe("codex@work")
  })

  it("waits for a connection on that source before it sends", async () => {
    // Still the other one's, until the switch completes.
    lifecycle.conn = connection("codex", "connected")
    renderDraftCard()
    expect(shell.props?.status).toBe("connecting")
    await send()
    expect(api.createConversation).not.toHaveBeenCalled()
    expect(lifecycle.handleSend).not.toHaveBeenCalled()
  })

  it("holds the message when that source is turned off meanwhile", async () => {
    renderDraftCard()
    await act(async () => {})
    expect(shell.props?.status).toBe("connected")

    sources.codexWork = "off"
    try {
      await act(() => refreshSources())
      // Still its source, though the connection up is on it.
      expect(agentPicker()?.source?.value).toBe("codex@work")
      expect(shell.props?.status).toBe("disconnected")
      expect(lifecycle.options?.isActive).toBe(false)
      await send()
      expect(api.createConversation).not.toHaveBeenCalled()
      expect(lifecycle.handleSend).not.toHaveBeenCalled()
    } finally {
      sources.codexWork = "on"
      await act(() => refreshSources())
    }
    expect(shell.props?.status).toBe("connected")
    expect(lifecycle.options?.isActive).toBe(true)
  })

  it("reads as disconnected when that source can't start", () => {
    readiness.blocked = true
    lifecycle.conn = connection("codex", "connected")
    renderDraftCard()
    expect(shell.props?.status).toBe("disconnected")
  })
})

describe("a card with nothing to run on, or stopped", () => {
  beforeEach(() => {
    shell.props = null
    transcript.props = null
    registry.agents = [agent("codex", "2.0.0")]
    lifecycle.conn = connection("codex", "connected")
    lifecycle.handleSend.mockReset()
    resetConversationRuntimeStore()
  })
  afterEach(() => cleanup())

  async function renderPinned() {
    render(
      <CanvasConversationSurface
        contextKey="canvas-node-1"
        conversationId={5}
        agentType="codex"
        isActive
      />
    )
    await act(async () => {})
  }

  function stopped(phase: ConversationStop["phase"]): ConversationStop {
    return {
      conversation_id: 5,
      attempt_id: "a1",
      instance: "codex",
      reason: "usage_limit",
      phase,
    }
  }

  it("lets the composer ask for what is missing", async () => {
    needed.onSendHeld = vi.fn()
    renderDraftCard()
    expect(shell.props?.onSendHeld).toBe(needed.onSendHeld)
    expect(needed.options?.enabled).toBe(true)
  })

  it("leaves that alone while the agent itself has to be set up", async () => {
    readiness.agentMissing = true
    renderDraftCard()
    expect(needed.options?.enabled).toBe(false)
  })

  it.each(["asking", "waiting"] as const)(
    "sends at once while a stop is %s, though its turn is held open",
    async (phase) => {
      stops.stop = stopped(phase)
      lifecycle.conn = connection("codex", "prompting")
      await renderPinned()
      expect(shell.props?.status).toBe("connected")
      expect(transcript.props?.stopped).toBe(true)

      await act(async () => {
        ;(shell.props?.onSend as (draft: PromptDraft) => void)(draft)
      })
      expect(lifecycle.handleSend).toHaveBeenCalledTimes(1)
    }
  )

  it("reads as answering again once the stop is being acted on", async () => {
    stops.stop = stopped("taken")
    lifecycle.conn = connection("codex", "prompting")
    await renderPinned()
    expect(shell.props?.status).toBe("prompting")
    expect(transcript.props?.stopped).toBe(true)
  })

  it("is an ordinary card otherwise", async () => {
    lifecycle.conn = connection("codex", "prompting")
    await renderPinned()
    expect(shell.props?.status).toBe("prompting")
    expect(transcript.props?.stopped).toBe(false)
  })
})

describe("a card whose next message goes to another agent", () => {
  type SendOpts = { onSendFailed?: (error: unknown) => void }

  /** Codex's conversation, with Claude Code picked for its next message. */
  const picked = (more: Partial<NextPick> = {}): ConversationSource => ({
    conversation_id: 5,
    instance: "codex",
    next: { instance: "claude_code", ...more },
  })

  beforeEach(() => {
    shell.props = null
    transcript.props = null
    registry.agents = [agent("claude_code", "1.0.0"), agent("codex", "2.0.0")]
    lifecycle.conn = connection("codex", "connected")
    lifecycle.handleSend.mockReset()
    resetConversationRuntimeStore()
    rememberAgentOptions(
      "claude_code",
      "claude_code",
      { modes: CLAUDE_MODES.available_modes, options: CLAUDE_CONFIG },
      { folder: null, values: { mode: "default", options: {} } }
    )
    agents.source = picked()
    agents.options = {
      agents: [
        { agent: "claude_code", instance: "claude_code", carried: "recent" },
      ],
    }
    agents.switchSource.mockReset().mockImplementation(async () => picked())
  })
  afterEach(() => cleanup())

  async function renderPinned() {
    const card = () => (
      <CanvasConversationSurface
        contextKey="canvas-node-1"
        conversationId={5}
        agentType="codex"
        isActive
      />
    )
    const { rerender } = render(card())
    await act(async () => {})
    return () => act(async () => rerender(card()))
  }

  const send = () =>
    act(async () => {
      ;(shell.props?.onSend as (draft: PromptDraft) => void)(draft)
    })
  const failsWith = (error: unknown) =>
    lifecycle.handleSend.mockImplementationOnce(
      (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) =>
        opts.onSendFailed?.(error)
    )
  /** Tells the message that went out what became of it. */
  const refuse = (error: unknown) => {
    const { onSendFailed } = lifecycle.handleSend.mock.lastCall?.[2] as SendOpts
    return act(async () => onSendFailed?.(error))
  }
  const BUSY = {
    code: "source_busy",
    message: "busy",
    params: { tasks: ["npm run dev"] },
  }
  const unsent = () => selectUnsent(useUnsentPromptsStore.getState(), 5)

  it("is picked in the agent settings, and not where that can't be", async () => {
    agents.source = { conversation_id: 5, instance: "codex" }
    await renderPinned()
    const open = () => act(async () => agentPicker()?.next?.onOpenChange(true))
    await open()
    expect(agentPicker()?.locked).toBe(false)
    await act(async () => agentPicker()?.onSelect("claude_code"))
    expect(agents.switchSource.mock.lastCall?.[0]).toMatchObject({
      conversationId: 5,
      to: "claude_code",
      when: "next_message",
    })
    expect(shell.props?.nextAgent).toBe("claude_code")

    agents.options = { agents: [], refused: "other" }
    await open()
    expect(agentPicker()?.locked).toBe(true)
  })

  it("shows that one in the composer, and the one before in what runs", async () => {
    lifecycle.conn = connection("codex", "prompting")
    const rerender = await renderPinned()
    expect(lifecycle.options?.agentType).toBe("codex")
    expect(transcript.props?.agentType).toBe("codex")
    expect(shell.props).toMatchObject({
      agentType: "codex",
      agentName: "Codex",
      nextAgent: "claude_code",
      status: "prompting",
      modes: CLAUDE_MODES.available_modes,
    })
    expect(needed.options?.agentType).toBe("claude_code")
    expect(agentPicker()).toMatchObject({
      turnRuns: true,
      error: null,
      next: { inUse: "codex", pending: { carried: "recent", mode: null } },
    })

    // Its session has taken the place of the one before.
    lifecycle.conn = connection("claude_code", "prompting")
    await rerender()
    expect(shell.props).toMatchObject({
      agentType: "claude_code",
      agentName: "Claude Code",
      nextAgent: null,
      status: "prompting",
    })
  })

  it.each(["connecting", "disconnected", "error"])(
    "takes a message for it while the one before is %s",
    async (status) => {
      lifecycle.conn = connection("codex", status)
      await renderPinned()
      expect(shell.props?.status).toBe("connected")
      expect(shell.props?.selectorsLoading).toBe(false)
      expect(needed.options?.ready).toBe(true)
      await send()
      expect(lifecycle.handleSend).toHaveBeenCalledOnce()
    }
  )

  it("reads as disconnected when it can't start", async () => {
    readiness.blocked = true
    await renderPinned()
    expect(shell.props?.status).toBe("disconnected")
    expect(needed.options?.ready).toBe(false)
  })

  it("has the user pick its mode before anything is sent", async () => {
    agents.options = {
      agents: [
        { agent: "claude_code", instance: "claude_code", asks_mode: true },
      ],
    }
    await renderPinned()
    expect(needed.options?.ready).toBe(false)
    act(() => (shell.props?.onSendHeld as () => void)())
    expect(agentPicker()?.next).toMatchObject({
      panel: { open: true },
      pending: { mode: { agreed: false } },
    })

    // Set, it goes out.
    agents.switchSource.mockResolvedValue(picked({ start: { mode: "plan" } }))
    await act(async () => {
      ;(shell.props?.onModeChange as (id: string) => void)("plan")
    })
    expect(agents.switchSource.mock.lastCall?.[0]).toMatchObject({
      to: "claude_code",
      start: { mode: "plan" },
    })
    expect(shell.props?.onSendHeld).toBeUndefined()
    expect(needed.options?.ready).toBe(true)
  })

  it("waits until it is known that there is no mode to pick", async () => {
    const { options } = agents
    let read = () => {}
    agents.options = new Promise<AgentSwitchOptions>((resolve) => {
      read = () => resolve(options)
    })
    await renderPinned()
    expect(needed.options?.ready).toBe(false)
    const goes = vi.fn()
    act(() => (shell.props?.onSendHeld as (send: () => void) => void)(goes))
    expect(goes).not.toHaveBeenCalled()
    await act(async () => read())
    expect(goes).toHaveBeenCalledOnce()
    expect(shell.props?.onSendHeld).toBeUndefined()
    expect(needed.options?.ready).toBe(true)
  })

  it("takes the attachments that one does, not the one before", async () => {
    const images = { image: true, audio: false, embedded_context: false }
    const none = { ...images, image: false }
    const session = (agentType: string, promptCapabilities: typeof images) => ({
      ...connection(agentType, "connected"),
      promptCapabilities,
    })
    lifecycle.conn = session("codex", images)
    localStorage.clear()
    resetKnownAgentOptionsForTest()
    const rerender = await renderPinned()
    expect(shell.props?.promptCapabilities).toEqual(none)
    // A message with one waits until that is known.
    const goes = vi.fn()
    act(() =>
      (shell.props?.onAttachmentsHeld as (send: () => void) => void)(goes)
    )
    expect(goes).not.toHaveBeenCalled()
    act(() =>
      rememberAgentOptions("claude_code", "claude_code", {
        modes: CLAUDE_MODES.available_modes,
        options: CLAUDE_CONFIG,
        prompt: images,
      })
    )
    expect(goes).toHaveBeenCalledOnce()
    expect(shell.props?.onAttachmentsHeld).toBeUndefined()
    lifecycle.conn = session("codex", none)
    await rerender()
    expect(shell.props?.promptCapabilities).toEqual(images)
    // Its own session has the last word.
    lifecycle.conn = session("claude_code", none)
    await rerender()
    expect(shell.props?.promptCapabilities).toEqual(none)
  })

  it("sends a refused message nowhere else than it was to go", async () => {
    await renderPinned()
    await send()
    agents.switchSource.mockResolvedValue({
      conversation_id: 5,
      instance: "codex",
    })
    await act(async () => agentPicker()?.onSelect("codex"))
    expect(shell.props?.nextAgent).toBeNull()
    await refuse(BUSY)
    expect(screen.queryByRole("button", { name: "busy.stop" })).toBeNull()
    expect(lifecycle.handleSend).toHaveBeenCalledOnce()
    expect(unsent()).toEqual([
      expect.objectContaining({ draft, delivery: "not_sent" }),
    ])
  })

  it("keeps a message that is refused once the card is gone", async () => {
    await renderPinned()
    await send()
    cleanup()
    await refuse(BUSY)
    expect(lifecycle.handleSend).toHaveBeenCalledOnce()
    expect(unsent()).toEqual([
      expect.objectContaining({ draft, delivery: "not_sent" }),
    ])
  })

  it("sends once the user agreed to end what runs in the background", async () => {
    failsWith(BUSY)
    await renderPinned()
    await send()
    expect(timelineOf(5)).toHaveLength(0)
    expect(unsent()).toEqual([])

    fireEvent.click(screen.getByRole("button", { name: "busy.stop" }))
    await waitFor(() => expect(lifecycle.handleSend).toHaveBeenCalledTimes(2))
    expect(agents.switchSource.mock.lastCall?.[0]).toMatchObject({
      to: "claude_code",
      stopBackgroundWork: true,
    })
    expect(lifecycle.handleSend.mock.calls[1]?.[0]).toBe(draft)
    expect(unsent()).toEqual([])
  })

  it("keeps a message it couldn't start for over the composer", async () => {
    failsWith({
      code: "source_not_switched",
      message: "not switched",
      params: { to: "claude_code", message: "not signed in" },
    })
    await renderPinned()
    await send()
    expect(unsent()).toEqual([
      expect.objectContaining({ draft, delivery: "not_sent" }),
    ])
    expect(shell.props?.injectContent).toBeNull()
  })
})

// A card has no message queue. Its composer holds a message written while the
// card can SEE the agent answering, but a send can still meet a turn the card
// hadn't heard of yet — one started from another surface, or its `prompting`
// still on the way — and the backend turns it away. That bounce used to roll
// the message back and stop there: no notice, and the composer had already
// cleared itself for it, so the message was simply gone (#991).
describe("a send the running turn turns away", () => {
  beforeEach(() => {
    shell.props = null
    registry.agents = [agent("codex", "2.0.0")]
    lifecycle.conn = connection("codex", "connected")
    lifecycle.handleSend.mockReset()
    api.createConversation.mockReset()
    vi.mocked(notify).mockReset()
    resetConversationRuntimeStore()
  })
  afterEach(() => cleanup())

  type SendOpts = {
    onAdmitted?: () => void
    onDispatch?: () => void
    onNotSent?: () => void
    onTurnInProgress?: () => void
    onSendFailed?: (error: unknown) => void
  }

  /** The backend's verdict on the send, as the lifecycle hook reports it. */
  function sendEndsIn(outcome: "turn-in-progress" | "error") {
    lifecycle.handleSend.mockImplementation(
      (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) => {
        if (outcome === "turn-in-progress") opts.onTurnInProgress?.()
        else opts.onSendFailed?.(new Error("payload too large"))
      }
    )
  }

  function renderPinnedCard() {
    return render(
      <CanvasConversationSurface
        contextKey="canvas-node-1"
        conversationId={5}
        agentType="codex"
        isActive
      />
    )
  }

  async function send(message: PromptDraft) {
    const onSend = shell.props?.onSend as (draft: PromptDraft) => void
    await act(async () => {
      onSend(message)
    })
  }

  it("hands the message back to the composer and says why", async () => {
    sendEndsIn("turn-in-progress")
    renderPinnedCard()
    const message: PromptDraft = {
      blocks: [{ type: "text", text: "12" }],
      displayText: "12",
    }

    await send(message)

    // Out of the transcript, since it was never delivered, without leaving the
    // session pinned to a persist that will never come...
    expect(timelineOf(5)).toHaveLength(0)
    expect(
      useConversationRuntimeStore.getState().byConversationId.get(5)?.syncState
    ).toBe("idle")
    // ...and back in the composer, whole, with the reason on screen.
    expect(shell.props?.injectContent).toEqual({ handBack: message.blocks })
    expect(notify).toHaveBeenCalledWith(
      expect.objectContaining({ level: "info", title: "heldWhileResponding" })
    )

    // Handed back once: the composer has it now.
    act(() => (shell.props?.onInjectConsumed as () => void)())
    expect(shell.props?.injectContent).toBeNull()
  })

  it("offers a second bounced message once the composer has taken the first", async () => {
    sendEndsIn("turn-in-progress")
    renderPinnedCard()
    const first: PromptDraft = {
      blocks: [{ type: "text", text: "first" }],
      displayText: "first",
    }
    const second: PromptDraft = {
      blocks: [{ type: "text", text: "second" }],
      displayText: "second",
    }

    await send(first)
    const offered = shell.props?.injectContent
    await send(second)

    // The first stays on offer, the SAME object: a new one would cancel the
    // frame the composer scheduled to take it.
    expect(shell.props?.injectContent).toBe(offered)
    expect(offered).toEqual({ handBack: first.blocks })
    act(() => (shell.props?.onInjectConsumed as () => void)())
    expect(shell.props?.injectContent).toEqual({ handBack: second.blocks })
    act(() => (shell.props?.onInjectConsumed as () => void)())
    expect(shell.props?.injectContent).toBeNull()
  })

  it("hands back a draft card's first message the same way", async () => {
    sendEndsIn("turn-in-progress")
    api.createConversation.mockResolvedValue(42)
    renderDraftCard()

    await send(draft)

    expect(lifecycle.handleSend).toHaveBeenCalledTimes(1)
    expect(shell.props?.injectContent).toEqual({ handBack: draft.blocks })
  })

  /** Holds the backend's answer back: the function gives it, a refusal for
   *  what the conversation runs on. */
  function sendWaits() {
    let answer: () => void = () => {}
    lifecycle.handleSend.mockImplementation(
      (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) => {
        answer = () =>
          opts.onSendFailed?.({
            code: "source_gone",
            message: "choose another one",
            params: { instance: "codex", because: "turned_off" },
          })
      }
    )
    return () => act(() => answer())
  }

  it("hands a message back that is refused for what it runs on", async () => {
    const refuse = sendWaits()
    api.createConversation.mockResolvedValue(42)
    renderDraftCard()
    await send(draft)

    refuse()
    expect(shell.props?.injectContent).toEqual({ handBack: draft.blocks })
    expect(selectUnsent(useUnsentPromptsStore.getState(), 42)).toEqual([])
  })

  it("lists it where the new conversation's card took this one's place", async () => {
    const refuse = sendWaits()
    api.createConversation.mockResolvedValue(42)
    const card = renderDraftCard()
    await send(draft)
    card.unmount()

    refuse()
    expect(selectUnsent(useUnsentPromptsStore.getState(), 42)).toEqual([
      expect.objectContaining({ draft, delivery: "not_sent" }),
    ])
  })

  it("keeps any other failed message over the composer, not in it", async () => {
    sendEndsIn("error")
    renderPinnedCard()

    await send(draft)

    expect(timelineOf(5)).toHaveLength(0)
    expect(shell.props?.injectContent).toBeNull()
    expect(notify).not.toHaveBeenCalled()
    expect(selectUnsent(useUnsentPromptsStore.getState(), 5)).toEqual([
      expect.objectContaining({
        draft,
        delivery: "not_sent",
        reason: "payload too large",
      }),
    ])
    // Its own notice says so: no toast on top.
    expect(lifecycle.handleSend.mock.calls[0]?.[2]).toMatchObject({
      showsSendFailure: true,
    })
    expect(lifecycle.handleSend).toHaveBeenCalledTimes(1)
  })

  it("lists one that found its connection gone, having no queue for it", async () => {
    lifecycle.handleSend.mockImplementation(
      (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) =>
        opts.onNotSent?.()
    )
    renderPinnedCard()

    await send(draft)

    expect(timelineOf(5)).toHaveLength(0)
    expect(shell.props?.injectContent).toBeNull()
    expect(selectUnsent(useUnsentPromptsStore.getState(), 5)).toEqual([
      expect.objectContaining({ draft, delivery: "not_sent", reason: null }),
    ])
    expect(lifecycle.handleSend).toHaveBeenCalledTimes(1)
  })

  it("keeps the next one in the composer while the one before has no answer", async () => {
    let first: SendOpts = {}
    lifecycle.handleSend.mockImplementation(
      (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) => {
        first = opts
        opts.onDispatch?.()
      }
    )
    renderPinnedCard()
    await send(draft)

    const onSend = shell.props?.onSend as (draft: PromptDraft) => unknown
    await act(async () => expect(onSend(draft)).toBe(false))
    expect(lifecycle.handleSend).toHaveBeenCalledTimes(1)
    expect(timelineOf(5)).toHaveLength(1)
    expect(notify).toHaveBeenCalledWith(
      expect.objectContaining({ level: "info", title: "heldWhileResponding" })
    )

    act(() => first.onAdmitted?.())
    await send(draft)
    expect(lifecycle.handleSend).toHaveBeenCalledTimes(2)
  })
})

describe("going on with a turn that Codeg's closing cut off", () => {
  type SendOpts = {
    continuesCutOff?: boolean
    onAlreadyContinued?: () => void
    onNotSent?: () => void
    onTurnInProgress?: () => void
  }
  const refreshConversations = vi.fn(async () => {})
  const refetchDetail = vi.spyOn(
    useConversationRuntimeStore.getState().actions,
    "refetchDetail"
  )

  beforeEach(() => {
    shell.props = null
    transcript.props = null
    registry.agents = [agent("codex", "2.0.0")]
    lifecycle.conn = {
      ...connection("codex", "connected"),
      connectedWorkingDir: "/tmp/proj",
    }
    lifecycle.handleSend.mockReset()
    vi.mocked(notify).mockReset()
    refreshConversations.mockClear()
    refetchDetail.mockReset()
    refetchDetail.mockResolvedValue(null)
    resetConversationRuntimeStore()
    resetAppWorkspaceStore()
    useAppWorkspaceStore.setState({
      conversations: [
        {
          id: 5,
          folder_id: 7,
          agent_type: "codex",
          kind: "regular",
          cut_off_at: "2026-12-20T00:00:00Z",
        } as unknown as DbConversationSummary,
      ],
      allFolders: [{ id: 7, path: "/tmp/proj" } as unknown as FolderDetail],
      refreshConversations,
    })
  })
  afterEach(() => {
    cleanup()
    resetAppWorkspaceStore()
  })

  function renderCutOffCard() {
    render(
      <CanvasConversationSurface
        contextKey="canvas-node-1"
        conversationId={5}
        agentType="codex"
        isActive
      />
    )
    return (transcript.props?.continueCutOff as ContinueCutOff).onContinue
  }

  it("continue_twice_sends_once: the second is taken away without an error", async () => {
    lifecycle.handleSend
      .mockImplementationOnce(() => {})
      .mockImplementationOnce(
        (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) =>
          opts.onAlreadyContinued?.()
      )
    const onContinue = renderCutOffCard()
    await act(async () => {
      onContinue()
      onContinue()
    })
    expect(lifecycle.handleSend).toHaveBeenCalledTimes(2)
    for (const call of lifecycle.handleSend.mock.calls) {
      expect(call[2]).toMatchObject({
        conversationId: 5,
        continuesCutOff: true,
      })
    }
    // The first one's message stays; the second leaves nothing behind but a
    // fresh look at the conversation.
    expect(timelineOf(5)).toHaveLength(1)
    expect(notify).not.toHaveBeenCalled()
    expect(shell.props?.injectContent).toBeNull()
    expect(selectUnsent(useUnsentPromptsStore.getState(), 5)).toEqual([])
    expect(refreshConversations).toHaveBeenCalledTimes(1)
    expect(refetchDetail).toHaveBeenCalledExactlyOnceWith(5)
  })

  it("drops one that finds a turn running, rather than handing it back", async () => {
    lifecycle.handleSend.mockImplementation(
      (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) =>
        opts.onTurnInProgress?.()
    )
    const onContinue = renderCutOffCard()
    await act(async () => onContinue())
    expect(timelineOf(5)).toHaveLength(0)
    expect(shell.props?.injectContent).toBeNull()
    expect(notify).not.toHaveBeenCalled()
  })

  it("offers it again when its connection was gone, and lists nothing", async () => {
    lifecycle.handleSend.mockImplementation(
      (_draft: PromptDraft, _modeId: unknown, opts: SendOpts) =>
        opts.onNotSent?.()
    )
    const onContinue = renderCutOffCard()
    await act(async () => onContinue())
    expect(timelineOf(5)).toHaveLength(0)
    expect(selectUnsent(useUnsentPromptsStore.getState(), 5)).toEqual([])
  })

  const list = (prompt: Partial<UnsentPrompt>) =>
    act(() =>
      addUnsentPrompt(5, {
        opId: "m-1",
        draft,
        modeId: null,
        delivery: "not_sent",
        reason: null,
        ...prompt,
      })
    )

  it("isn't offered beside that turn's own message, and is once it is dropped", async () => {
    renderCutOffCard()
    list({ delivery: "unknown", sentAt: Date.now() })
    expect(transcript.props?.continueCutOff).toBeNull()
    act(() => removeUnsentPrompt(5, "m-1"))
    expect(transcript.props?.continueCutOff).not.toBeNull()
  })

  it("is offered with what waited behind that turn", () => {
    renderCutOffCard()
    list({})
    expect(transcript.props?.continueCutOff).not.toBeNull()
    // A note for the turn, which nobody can be asked about.
    list({ delivery: "unconfirmed" })
    expect(transcript.props?.continueCutOff).not.toBeNull()
  })

  it("leaves an ordinary message ordinary", async () => {
    renderCutOffCard()
    const onSend = shell.props?.onSend as (draft: PromptDraft) => void
    await act(async () => onSend(draft))
    const opts = lifecycle.handleSend.mock.calls[0]?.[2] as SendOpts
    expect(opts.continuesCutOff).toBeUndefined()
  })
})

it("hands a queued first send to creating ownership before consuming it, through prompt admission", async () => {
  lifecycle.conn = {
    ...connection("codex", "connected"),
    connectedWorkingDir: "/tmp/proj",
  }
  registry.agents = [agent("codex", "2.0.0")]
  resetConversationRuntimeStore()
  const events: string[] = []
  let finishCreate!: (value: {
    conversationId: number
    folderId: number
  }) => void
  let finishSend!: () => void
  const created = new Promise<{ conversationId: number; folderId: number }>(
    (resolve) => {
      finishCreate = resolve
    }
  )
  const sent = new Promise<void>((resolve) => {
    finishSend = resolve
  })
  lifecycle.handleSend.mockReturnValue(sent)
  render(
    <CanvasConversationSurface
      contextKey="queued-ask"
      conversationId={null}
      agentType="codex"
      draftTarget={{ kind: "folder", folderId: 7, workingDir: "/tmp/proj" }}
      initialSend={{ draft, modeId: null }}
      createDraftConversation={() => created}
      onCreatingChange={(value) => events.push(`creating:${value}`)}
      onInitialSendConsumed={() => events.push("consumed")}
      isActive={false}
      connectInBackground
    />
  )
  expect(events).toEqual(["creating:true", "consumed"])
  await act(async () => {
    finishCreate({ conversationId: 42, folderId: 7 })
  })
  expect(events).toEqual(["creating:true", "consumed"])
  await act(async () => {
    finishSend()
  })
  expect(events).toEqual(["creating:true", "consumed", "creating:false"])
})

it("says a follow-up is on its way until the agent has it, overlapping ones as one", async () => {
  lifecycle.conn = {
    ...connection("codex", "connected"),
    connectedWorkingDir: "/tmp/proj",
  }
  registry.agents = [agent("codex", "2.0.0")]
  resetConversationRuntimeStore()
  const answers: (() => void)[] = []
  lifecycle.handleSend.mockImplementation(
    () => new Promise<void>((resolve) => answers.push(resolve))
  )
  const sending = vi.fn()
  render(
    <CanvasConversationSurface
      contextKey="ask"
      conversationId={5}
      agentType="codex"
      draftTarget={{ kind: "folder", folderId: 7, workingDir: "/tmp/proj" }}
      onCreatingChange={sending}
    />
  )
  const onSend = shell.props?.onSend as (draft: PromptDraft) => void
  act(() => {
    onSend(draft)
    onSend(draft)
  })
  expect(answers).toHaveLength(2)
  await act(async () => answers[0]())
  expect(sending).toHaveBeenLastCalledWith(true)
  await act(async () => answers[1]())
  expect(sending).toHaveBeenLastCalledWith(false)
})

it("lists a follow-up that did not go out once its composer is off screen", async () => {
  lifecycle.conn = {
    ...connection("codex", "connected"),
    connectedWorkingDir: "/tmp/proj",
  }
  registry.agents = [agent("codex", "2.0.0")]
  resetConversationRuntimeStore()
  resetUnsentPrompts()
  let refuse!: () => void
  lifecycle.handleSend.mockImplementation(
    (
      _draft: PromptDraft,
      _modeId: unknown,
      opts: { onTurnInProgress?: () => void }
    ) =>
      new Promise<void>((resolve) => {
        refuse = () => {
          opts.onTurnInProgress?.()
          resolve()
        }
      })
  )
  const surface = (isActive: boolean) => (
    <CanvasConversationSurface
      contextKey="ask"
      conversationId={5}
      agentType="codex"
      draftTarget={{ kind: "folder", folderId: 7, workingDir: "/tmp/proj" }}
      isActive={isActive}
    />
  )
  const view = render(surface(true))
  const onSend = shell.props?.onSend as (draft: PromptDraft) => void
  act(() => onSend(draft))
  view.rerender(surface(false))
  await act(async () => refuse())
  expect(shell.props?.injectContent).toBeNull()
  expect(selectUnsent(useUnsentPromptsStore.getState(), 5)).toEqual([
    expect.objectContaining({ draft, delivery: "not_sent" }),
  ])
})
