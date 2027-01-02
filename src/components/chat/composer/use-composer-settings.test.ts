import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { __resetAgentOptionsCacheForTests } from "@/components/automations/use-agent-options"
import { useConversationAgents } from "@/components/chat/source-menu/use-conversation-agents"
import type { PickTaken } from "@/contexts/acp/actions-context"
import type { UseConnectionReturn } from "@/hooks/use-connection"
import { getLastAdvertisedCommands } from "@/lib/advertised-commands-store"
import type {
  AgentOption,
  ConfigOption,
  ConversationSettings,
  NextPick,
} from "@/lib/agent-contract"
import { describeAgentOptions } from "@/lib/api"
import {
  getConversationSource,
  switchSource,
} from "@/lib/api/conversation-source"
import {
  getKnownAgentOptions,
  knownStartIn,
  rememberAgentOptions,
  resetKnownAgentOptionsForTest,
} from "@/lib/known-agent-options"
import {
  getSavedPrefsForConnect,
  saveConfigPreference,
} from "@/lib/selector-prefs-storage"
import type {
  SessionConfigOptionInfo,
  SessionModeInfo,
  SessionModeStateInfo,
} from "@/lib/types"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  noteConversationSettings,
  resetConversationSourcesForTest,
  takeAgentPickBack,
  useConversationSourceStore,
} from "@/stores/conversation-source-store"
import {
  resetHeldPicksForTest,
  useHeldPicksStore,
} from "@/stores/held-picks-store"

import {
  useComposerSettings,
  type UseComposerSettingsOptions,
} from "./use-composer-settings"

vi.mock("next-intl", () => {
  const t = (key: string) => key
  return { useTranslations: () => t }
})
vi.mock("sonner", () => ({ toast: { error: vi.fn() } }))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  describeAgentOptions: vi.fn(),
}))
vi.mock("@/lib/api/conversation-source", () => ({
  getAgentSwitchOptions: vi.fn(),
  getConversationSource: vi.fn(),
  setConversationStays: vi.fn(),
  settleAgentSwitch: vi.fn(),
  switchSource: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: async () => () => {},
  onTransportReconnect: () => null,
}))

const TAB = "tab-1"

const select = (
  id: string,
  current: string,
  values: string[]
): SessionConfigOptionInfo => ({
  id,
  name: id,
  category: id === "model" ? "model" : null,
  kind: {
    type: "select",
    current_value: current,
    options: values.map((value) => ({ value, name: value })),
    groups: [],
  },
})
const optionsOn = (model: string, effort: string) => [
  select("model", model, ["gpt-6", "mini"]),
  select("effort", effort, ["low", "high", "max"]),
]
const MODES: SessionModeInfo[] = [
  { id: "auto", name: "Auto" },
  { id: "plan", name: "Plan" },
]
const modesOn = (mode: string): SessionModeStateInfo => ({
  current_mode_id: mode,
  available_modes: MODES,
})

const setConfigOption = vi.fn<UseComposerSettingsOptions["setConfigOption"]>()
const setComposerMode = vi.fn<UseConnectionReturn["setComposerMode"]>()
const setModeId = vi.fn<UseComposerSettingsOptions["setModeId"]>()

const conn = (more: Partial<UseConnectionReturn> = {}) =>
  ({
    connectionId: null,
    agentType: null,
    status: null,
    selectorsReady: false,
    selectorsLocked: false,
    composerModeId: null,
    modes: null,
    configOptions: null,
    optionsUnanswered: false,
    setComposerMode,
    ...more,
  }) as unknown as UseConnectionReturn
/** A session that is up, on these. */
const ready = (
  model: string,
  effort: string,
  more: Partial<UseConnectionReturn> = {}
) =>
  conn({
    connectionId: "conn-1",
    agentType: "codex",
    status: "connected",
    selectorsReady: true,
    modes: modesOn("auto"),
    configOptions: optionsOn(model, effort),
    ...more,
  })

const DRAFT: UseComposerSettingsOptions = {
  contextKey: TAB,
  agentType: "codex",
  composerSource: { source: "codex", preview: null },
  conversationId: null,
  folder: "/repo",
  workingDir: "/repo",
  runtimeConversationId: 5,
  conn: conn(),
  turnRuns: false,
  connIsForOtherAgent: false,
  usable: true,
  starting: true,
  modeId: null,
  setModeId,
  isDraftForDefaults: () => true,
  setConfigOption,
}
const CONVERSATION: UseComposerSettingsOptions = {
  ...DRAFT,
  conversationId: 5,
  isDraftForDefaults: () => false,
}

function show(initialProps: UseComposerSettingsOptions) {
  return renderHook(
    (props: UseComposerSettingsOptions) => useComposerSettings(props),
    { initialProps }
  )
}
type Shown = ReturnType<typeof show>["result"]

/** Every setting that is shown, by id. */
const shown = ({ current }: Shown) => ({
  mode: current.selectedModeId,
  ...Object.fromEntries(
    current.configOptions.map((o) => [o.id, o.kind.current_value])
  ),
})

/** What codex offers was seen here before, in a new conversation. */
const seen = () =>
  rememberAgentOptions(
    "codex",
    "codex",
    { modes: MODES, options: optionsOn("gpt-6", "high") },
    {
      folder: "/repo",
      values: { mode: "auto", options: { model: "gpt-6", effort: "high" } },
    }
  )
/** Conversation 5 was read, last run with these. */
const lastRanWith = (settings?: ConversationSettings) =>
  useConversationSourceStore.setState({
    sources: { 5: { conversation_id: 5, instance: "codex", settings } },
  })
/** The session's own account of itself. */
const report = (instance: string, options?: ConfigOption[]) =>
  act(() => {
    useConversationRuntimeStore
      .getState()
      .actions.setTranscript(
        5,
        transcriptFromSnapshot(
          { seq: 1, session: { instance, options } },
          "conn-1"
        )
      )
  })

/** The next option set answers when told to. */
function slowSet() {
  let answer: (taken: PickTaken) => void = () => {}
  setConfigOption.mockImplementationOnce(
    () => new Promise<PickTaken>((resolve) => (answer = resolve))
  )
  return (taken: PickTaken) => act(async () => answer(taken))
}

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  resetKnownAgentOptionsForTest()
  resetHeldPicksForTest()
  resetConversationRuntimeStore()
  resetConversationSourcesForTest()
  __resetAgentOptionsCacheForTests()
  // A row is what a test says it is.
  vi.mocked(getConversationSource).mockReturnValue(new Promise(() => {}))
  setConfigOption.mockResolvedValue(true)
  setComposerMode.mockResolvedValue(true)
})
afterEach(() => cleanup())

describe("before the session is up", () => {
  it("shows a draft on what new conversations begin with", () => {
    seen()
    const { result } = show(DRAFT)
    expect(shown(result)).toEqual({
      mode: "auto",
      model: "gpt-6",
      effort: "high",
    })
    expect(result.current.loading).toBe(false)
  })

  it("puts the saved default over that", () => {
    seen()
    saveConfigPreference("codex", "model", "mini")
    const { result } = show({ ...DRAFT, modeId: "plan" })
    expect(shown(result)).toEqual({
      mode: "plan",
      model: "mini",
      effort: "high",
    })
  })

  it("shows a conversation on its own settings, not on the default", () => {
    seen()
    saveConfigPreference("codex", "model", "gpt-6")
    lastRanWith({ mode: "plan", options: { model: "mini", effort: "low" } })
    const { result } = show(CONVERSATION)
    expect(shown(result)).toEqual({
      mode: "plan",
      model: "mini",
      effort: "low",
    })
    expect(result.current.loading).toBe(false)
  })

  it("shows one that was open here before on what it was then, until its row says", () => {
    seen()
    lastRanWith({ mode: "plan", options: { model: "mini", effort: "low" } })
    act(() =>
      noteConversationSettings(5, "codex", { options: { model: "gpt-6" } })
    )
    // The next time Codeg is opened.
    act(() => useConversationSourceStore.setState({ sources: {} }))
    const { result } = show(CONVERSATION)
    expect(shown(result)).toMatchObject({ model: "gpt-6" })
    expect(result.current.loading).toBe(false)
    act(() => lastRanWith({ options: { model: "mini" } }))
    expect(shown(result)).toMatchObject({ model: "mini" })
  })

  it("says no value of a conversation it doesn't know one of", () => {
    seen()
    const { result } = show(CONVERSATION)
    expect(shown(result)).toEqual({ mode: null, model: "", effort: "" })
    // Not a placeholder: what there is to set is known.
    expect(result.current.loading).toBe(false)
    // Its row is read, and is from before these were recorded.
    act(() => lastRanWith())
    expect(shown(result)).toEqual({ mode: null, model: "", effort: "" })
    expect(result.current.loading).toBe(false)
  })

  it("waits for an agent that was never seen here", () => {
    const { result, rerender } = show(DRAFT)
    expect(result.current.configOptions).toEqual([])
    expect(result.current.loading).toBe(true)
    // Nothing is coming: it failed to start.
    rerender({ ...DRAFT, starting: false })
    expect(result.current.loading).toBe(false)
  })

  it("waits for nothing of an agent known to have no settings", () => {
    rememberAgentOptions("codex", "codex", { modes: [], options: [] })
    const { result } = show(DRAFT)
    expect(result.current.configOptions).toEqual([])
    expect(result.current.loading).toBe(false)
  })

  it("shows nothing of what an agent offered that can't run now", () => {
    seen()
    const { result } = show({ ...DRAFT, usable: false, starting: false })
    expect(result.current.modes).toBeNull()
    expect(result.current.configOptions).toEqual([])
    expect(result.current.loading).toBe(false)
  })
})

describe("the session's answer", () => {
  it("renders nothing new when it is what was shown", () => {
    seen()
    const { result, rerender } = show(DRAFT)
    const { modes, configOptions } = result.current
    rerender({ ...DRAFT, conn: ready("gpt-6", "high") })
    expect(result.current.modes).toBe(modes)
    expect(result.current.configOptions).toBe(configOptions)
  })

  it("takes the place of what was shown when it differs", () => {
    seen()
    lastRanWith({ mode: "plan", options: { model: "mini" } })
    const { result, rerender } = show(CONVERSATION)
    rerender({ ...CONVERSATION, conn: ready("gpt-6", "low") })
    expect(shown(result)).toEqual({
      mode: "auto",
      model: "gpt-6",
      effort: "low",
    })
    // It is what the conversation is on from now on.
    expect(
      useConversationSourceStore.getState().sources[5]?.settings
    ).toMatchObject({
      mode: "auto",
      options: { model: "gpt-6", effort: "low" },
    })
  })

  it("goes over a row that was read before it was recorded there", () => {
    seen()
    const { result, rerender } = show({
      ...CONVERSATION,
      conn: ready("mini", "low"),
    })
    // A conversation just begun.
    act(() => lastRanWith())
    rerender(CONVERSATION)
    expect(shown(result)).toEqual({
      mode: "auto",
      model: "mini",
      effort: "low",
    })
  })

  it("is none for the agent selected while it is another's", () => {
    seen()
    const { result } = show({
      ...DRAFT,
      connIsForOtherAgent: true,
      conn: ready("mini", "low", { agentType: "claude_code" }),
    })
    expect(shown(result)).toMatchObject({ model: "gpt-6", effort: "high" })
  })

  it("is remembered under the source the session is on", () => {
    report("codex@work")
    const prompt = { image: true, audio: false, embedded_context: true }
    const session = ready("mini", "low", { promptCapabilities: prompt })
    show({ ...DRAFT, conn: session })
    expect(getKnownAgentOptions("codex", "codex")).toBeNull()
    const known = getKnownAgentOptions("codex", "codex@work")
    expect(known?.prompt).toEqual(prompt)
    expect(known?.options.map((option) => option.id)).toEqual([
      "model",
      "effort",
    ])
    expect(known && knownStartIn(known, "/repo")).toEqual({
      mode: "auto",
      options: { model: "mini", effort: "low" },
    })
  })

  it("isn't remembered while its models are still coming in", () => {
    report("codex", [
      {
        id: "model",
        name: "Model",
        category: "model",
        apply: "live",
        value_source: "reported",
        disabled_reason: "models_loading",
        type: "select",
        value: "gpt-6",
        choices: [],
      },
    ])
    show({ ...DRAFT, conn: ready("gpt-6", "high") })
    expect(getKnownAgentOptions("codex", "codex")).toBeNull()
  })
})

describe("a pick no session can take yet", () => {
  it("shows at once, and is set before anything is sent", async () => {
    seen()
    const { result, rerender } = show(DRAFT)
    act(() => result.current.changeOption("effort", "low"))
    expect(shown(result)).toMatchObject({ model: "gpt-6", effort: "low" })
    expect(getSavedPrefsForConnect("codex").configValues).toEqual({
      effort: "low",
    })
    expect(setConfigOption).not.toHaveBeenCalled()

    // The session was asked for before the pick, and comes up without it.
    const answer = slowSet()
    rerender({ ...DRAFT, conn: ready("gpt-6", "high") })
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("effort", "low")
    expect(shown(result)).toMatchObject({ effort: "low" })
    expect(result.current.holding).toBe(true)

    rerender({ ...DRAFT, conn: ready("gpt-6", "low") })
    await answer(true)
    expect(shown(result)).toMatchObject({ effort: "low" })
    expect(result.current.holding).toBe(false)
    expect(setConfigOption).toHaveBeenCalledOnce()
  })

  it("waits for what the agent offers beside the one before it", async () => {
    seen()
    const { result, rerender } = show(DRAFT)
    act(() => result.current.changeOption("model", "gpt-6"))
    act(() => result.current.changeOption("effort", "high"))

    // The session is on another model, whose efforts don't have that one.
    const mini = [
      select("model", "mini", ["gpt-6", "mini"]),
      select("effort", "low", ["low"]),
    ]
    const up = (options: SessionConfigOptionInfo[], unanswered: boolean) => ({
      ...DRAFT,
      conn: ready("mini", "low", {
        configOptions: options,
        optionsUnanswered: unanswered,
      }),
    })
    rerender(up(mini, false))
    rerender(up(mini, true))
    await act(async () => {})
    expect(setConfigOption.mock.calls).toEqual([["model", "gpt-6"]])
    expect(result.current.holding).toBe(true)

    rerender(up(optionsOn("gpt-6", "low"), false))
    await act(async () => {})
    expect(setConfigOption).toHaveBeenLastCalledWith("effort", "high")
    expect(result.current.holding).toBe(false)
  })

  it("isn't set where the session came up with it", () => {
    seen()
    const { result, rerender } = show(DRAFT)
    act(() => result.current.changeOption("effort", "low"))
    rerender({ ...DRAFT, conn: ready("gpt-6", "low") })
    expect(setConfigOption).not.toHaveBeenCalled()
    expect(result.current.holding).toBe(false)
  })

  it("gives way to one of the same option made while it is being set", async () => {
    seen()
    const { result, rerender } = show(DRAFT)
    act(() => result.current.changeOption("effort", "low"))
    const answer = slowSet()
    rerender({ ...DRAFT, conn: ready("gpt-6", "high") })
    act(() => result.current.changeOption("effort", "max"))
    rerender({ ...DRAFT, conn: ready("gpt-6", "low") })
    expect(shown(result)).toMatchObject({ effort: "max" })

    await answer(true)
    expect(setConfigOption.mock.calls).toEqual([
      ["effort", "low"],
      ["effort", "max"],
    ])
    expect(result.current.holding).toBe(false)
  })

  it("is dropped where the session doesn't offer it", () => {
    seen()
    const { result, rerender } = show(DRAFT)
    act(() => result.current.changeOption("effort", "max"))
    const [model] = optionsOn("mini", "low")
    const configOptions = [model, select("effort", "low", ["low", "high"])]
    rerender({ ...DRAFT, conn: ready("mini", "low", { configOptions }) })
    expect(setConfigOption).not.toHaveBeenCalled()
    expect(shown(result)).toMatchObject({ model: "mini", effort: "low" })
    expect(result.current.holding).toBe(false)
  })

  it("goes with the agent, or the source, it was made for", () => {
    seen()
    const { result, rerender } = show(DRAFT)
    act(() => result.current.changeOption("effort", "low"))
    rerender({
      ...DRAFT,
      composerSource: { source: "codex@work", preview: null },
    })
    expect(useHeldPicksStore.getState().picks).toEqual({})

    rerender(DRAFT)
    act(() => result.current.changeOption("effort", "low"))
    rerender({
      ...DRAFT,
      agentType: "claude_code",
      composerSource: { source: "claude_code", preview: null },
    })
    expect(useHeldPicksStore.getState().picks).toEqual({})
    expect(setConfigOption).not.toHaveBeenCalled()
  })

  it("is a conversation's own, its mode included", async () => {
    seen()
    lastRanWith({ mode: "auto", options: { model: "gpt-6", effort: "high" } })
    const { result, rerender } = show(CONVERSATION)
    act(() => {
      result.current.changeMode("plan")
      result.current.changeOption("model", "mini")
    })
    expect(shown(result)).toMatchObject({ mode: "plan", model: "mini" })
    // Nothing of it is for new conversations.
    expect(getSavedPrefsForConnect("codex").configValues).toBeNull()
    expect(setModeId).not.toHaveBeenCalled()

    await act(async () =>
      rerender({ ...CONVERSATION, conn: ready("gpt-6", "high") })
    )
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("model", "mini")
    expect(setComposerMode).toHaveBeenCalledExactlyOnceWith("plan")
    expect(result.current.holding).toBe(false)
  })

  it("goes along when the draft becomes a conversation", () => {
    seen()
    const { result, rerender } = show(DRAFT)
    act(() => result.current.changeOption("effort", "low"))
    rerender(CONVERSATION)
    expect(shown(result)).toMatchObject({ effort: "low" })
    expect(Object.keys(useHeldPicksStore.getState().picks)).toHaveLength(1)
  })

  it("is kept when the connection went away under it", async () => {
    const { result, rerender } = show({
      ...DRAFT,
      conn: ready("gpt-6", "high"),
    })
    const answer = slowSet()
    act(() => result.current.changeOption("effort", "low"))
    rerender({
      ...DRAFT,
      conn: ready("gpt-6", "high", { status: "disconnected" }),
    })
    await answer(false)
    expect(shown(result)).toMatchObject({ effort: "low" })
    // Nothing takes messages, so none waits for this.
    expect(result.current.holding).toBe(false)

    await act(async () =>
      rerender({
        ...DRAFT,
        conn: ready("gpt-6", "high", { connectionId: "conn-2" }),
      })
    )
    expect(setConfigOption).toHaveBeenCalledTimes(2)
    expect(setConfigOption).toHaveBeenLastCalledWith("effort", "low")
    expect(result.current.holding).toBe(false)
  })
})

describe("a pick made during a turn that has to end first", () => {
  const idleOnly = (id: string): ConfigOption => ({
    id,
    name: id,
    category: "other",
    apply: "idle_only",
    value_source: "reported",
    type: "select",
    value: "",
    choices: [],
  })
  const at = (status: "prompting" | "connected", model = "gpt-6") => ({
    ...CONVERSATION,
    conn: ready(model, "high", { status }),
    turnRuns: status === "prompting",
  })
  const waiting = ({ current }: Shown) =>
    current.configOptions.filter((o) => o.waiting).map((o) => o.id)

  it("shows at once, and is set at its end, before anything is sent", async () => {
    report("codex", [idleOnly("model"), idleOnly("effort")])
    const { result, rerender } = show(at("prompting"))
    expect(result.current.configOptions.some((o) => o.lock)).toBe(false)
    act(() => result.current.changeOption("model", "mini"))
    act(() => result.current.changeOption("effort", "low"))
    expect(shown(result)).toMatchObject({ model: "mini", effort: "low" })
    expect(waiting(result)).toEqual(["model", "effort"])
    expect(setConfigOption).not.toHaveBeenCalled()
    // The turn goes on: what is written meanwhile isn't kept from it.
    expect(result.current.holding).toBe(false)

    const answer = slowSet()
    rerender(at("connected"))
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("model", "mini")
    expect(result.current.holding).toBe(true)
    rerender(at("connected", "mini"))
    await answer(true)
    expect(setConfigOption).toHaveBeenCalledTimes(2)
    expect(setConfigOption.mock.lastCall?.slice(0, 2)).toEqual([
      "effort",
      "low",
    ])
    expect(result.current.holding).toBe(false)
    expect(waiting(result)).toEqual([])
  })

  it("is set at once in one that stopped on what it ran on, before a message", async () => {
    report("codex", [idleOnly("model"), idleOnly("effort")])
    const { result, rerender } = show(at("prompting"))
    act(() => result.current.changeOption("effort", "low"))
    expect(setConfigOption).not.toHaveBeenCalled()

    // Still open, but nothing runs in it: a message would go out now.
    const answer = slowSet()
    rerender({ ...at("prompting"), turnRuns: false })
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("effort", "low")
    expect(result.current.holding).toBe(true)
    expect(waiting(result)).toEqual([])
    await answer(true)
    expect(result.current.holding).toBe(false)

    act(() => result.current.changeOption("model", "mini"))
    expect(setConfigOption).toHaveBeenCalledTimes(2)
  })

  it("is the conversation's wherever that is open, and set from one place", async () => {
    report("codex", [idleOnly("model"), idleOnly("effort")])
    const card = { ...at("prompting"), contextKey: "card-1" }
    const onCard = show(card)
    act(() => onCard.result.current.changeOption("model", "mini"))
    act(() => onCard.result.current.changeOption("effort", "low"))
    const inTab = show(at("prompting"))
    expect(shown(inTab.result)).toMatchObject({ model: "mini", effort: "low" })
    expect(waiting(inTab.result)).toEqual(["model", "effort"])

    // The turn ends for both: one sets them, and no message passes the other.
    const answer = slowSet()
    act(() => {
      onCard.rerender({ ...at("connected"), contextKey: "card-1" })
      inTab.rerender(at("connected"))
    })
    expect(setConfigOption.mock.calls).toEqual([["model", "mini"]])
    expect(inTab.result.current.holding).toBe(true)
    await answer(true)
    expect(setConfigOption.mock.calls).toHaveLength(2)
    expect(inTab.result.current.holding).toBe(false)
  })

  it("is set from the next place once the one it was picked in is closed", async () => {
    report("codex", [idleOnly("effort")])
    const onCard = show({ ...at("prompting"), contextKey: "card-1" })
    act(() => onCard.result.current.changeOption("effort", "low"))
    const inTab = show(at("prompting"))
    onCard.unmount()
    await act(async () => inTab.rerender(at("connected")))
    expect(setConfigOption).toHaveBeenCalledOnce()
    expect(useHeldPicksStore.getState().picks).toEqual({})
  })

  it("waits where the session hasn't said yet when it takes changes", async () => {
    const { result, rerender } = show(at("prompting"))
    act(() => result.current.changeOption("effort", "low"))
    expect(waiting(result)).toEqual(["effort"])
    report("codex", [idleOnly("effort")])
    expect(setConfigOption).not.toHaveBeenCalled()
    await act(async () => rerender(at("connected")))
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("effort", "low")
  })

  it("goes out as soon as the session says that it takes it during one", async () => {
    const { result } = show(at("prompting"))
    act(() => result.current.changeOption("effort", "low"))
    await act(async () =>
      report("codex", [{ ...idleOnly("effort"), apply: "live" }])
    )
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("effort", "low")
    expect(useHeldPicksStore.getState().picks).toEqual({})
  })

  it("is kept, and keeps messages back, when another turn began first", async () => {
    report("codex", [idleOnly("effort")])
    const { result, rerender } = show(at("prompting"))
    act(() => result.current.changeOption("effort", "low"))
    const first = slowSet()
    rerender(at("connected"))
    await first("later")
    expect(shown(result)).toMatchObject({ effort: "low" })
    expect(result.current.holding).toBe(true)

    // That turn shows here now, and ends.
    rerender(at("prompting"))
    expect(waiting(result)).toEqual(["effort"])
    await act(async () => new Promise((resolve) => setTimeout(resolve, 600)))
    expect(setConfigOption).toHaveBeenCalledOnce()
    await act(async () => rerender(at("connected")))
    expect(setConfigOption).toHaveBeenCalledTimes(2)
    expect(setConfigOption).toHaveBeenLastCalledWith("effort", "low")
    expect(result.current.holding).toBe(false)
  })

  it("isn't taken for set by a view opened while it is asked for", async () => {
    report("codex", [idleOnly("effort")])
    const before = show(at("prompting"))
    act(() => before.result.current.changeOption("effort", "low"))
    const first = slowSet()
    before.rerender(at("connected"))
    before.unmount()
    // Moved to another group: the connection shows the value asked for.
    const again = slowSet()
    const asking = {
      ...CONVERSATION,
      conn: ready("gpt-6", "low", { optionsUnanswered: true }),
    }
    const after = show(asking)
    expect(setConfigOption).toHaveBeenCalledTimes(2)
    await first("replaced")
    expect(after.result.current.holding).toBe(true)
    await again(true)
    expect(after.result.current.holding).toBe(false)
  })

  it("is asked for again when that turn never shows here", async () => {
    report("codex", [idleOnly("effort")])
    const { result } = show(at("connected"))
    const first = slowSet()
    act(() => result.current.changeOption("effort", "low"))
    const second = slowSet()
    await first("later")
    expect(result.current.holding).toBe(true)
    await second("later")
    expect(setConfigOption).toHaveBeenCalledTimes(2)
    await act(async () => new Promise((resolve) => setTimeout(resolve, 600)))
    expect(setConfigOption).toHaveBeenCalledTimes(3)
    expect(result.current.holding).toBe(false)
  })

  it("stays when the conversation goes on with another source meanwhile", async () => {
    report("codex", [idleOnly("effort")])
    const { result, rerender } = show(at("prompting"))
    act(() => result.current.changeOption("effort", "low"))
    const elsewhere = { source: "codex@work" as const, preview: null }
    rerender({ ...at("prompting"), composerSource: elsewhere })
    expect(waiting(result)).toEqual(["effort"])
    await act(async () =>
      rerender({ ...at("connected"), composerSource: elsewhere })
    )
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("effort", "low")
  })

  it("has one place record it while two differ on what the session is set to", async () => {
    lastRanWith()
    report("codex", [idleOnly("model")])
    const inTab = show(at("connected", "mini"))
    const onCard = show({ ...at("connected"), contextKey: "card-1" })
    await act(async () => {})
    const recorded = () =>
      useConversationSourceStore.getState().sources[5]?.settings?.options?.model
    expect(recorded()).toBe("mini")
    // The one left records it from then on.
    inTab.unmount()
    await act(async () => {})
    expect(recorded()).toBe("gpt-6")
    onCard.unmount()
  })

  it("leaves nothing to wait for once it is picked back", () => {
    report("codex", [idleOnly("model"), idleOnly("effort")])
    const { result } = show(at("prompting"))
    act(() => result.current.changeOption("effort", "low"))
    act(() => result.current.changeOption("effort", "high"))
    expect(shown(result)).toMatchObject({ effort: "high" })
    expect(waiting(result)).toEqual([])
    expect(useHeldPicksStore.getState().picks).toEqual({})
  })

  it("is set at once where the agent takes it during one", () => {
    report("codex", [{ ...idleOnly("effort"), apply: "live" }])
    const { result } = show(at("prompting"))
    act(() => result.current.changeOption("effort", "low"))
    expect(setConfigOption).toHaveBeenCalledOnce()
    expect(useHeldPicksStore.getState().picks).toEqual({})
  })
})

describe("another agent picked for the next message", () => {
  const CLAUDE_MODES: SessionModeInfo[] = [
    { id: "ask", name: "Ask" },
    { id: "full", name: "Full" },
  ]
  const claudeOptions = (model: string, effort: string) => [
    select("model", model, ["opus", "haiku"]),
    {
      ...select("effort", effort, ["low", "high", "xhigh"]),
      category: "thought_level",
    },
  ]
  /** What claude offers was seen here before, in a new conversation. */
  const claudeSeen = () =>
    rememberAgentOptions(
      "claude_code",
      "claude_code",
      { modes: CLAUDE_MODES, options: claudeOptions("opus", "high") },
      {
        folder: "/repo",
        values: { mode: "full", options: { model: "opus", effort: "high" } },
      }
    )
  /** Conversation 5 is with codex, and goes to claude with the next message:
   *  with what the user set, and what the backend says it starts with. */
  const goesToClaude = (
    set: Partial<NextPick> = {},
    starts: Partial<AgentOption> = {}
  ) =>
    useConversationSourceStore.setState({
      sources: {
        5: {
          conversation_id: 5,
          instance: "codex",
          settings: {
            mode: "plan",
            options: { model: "gpt-6", effort: "max" },
          },
          next: { instance: "claude_code", ...set },
        },
      },
      agentOptions: {
        5: {
          agents: [
            { agent: "claude_code", instance: "claude_code", ...starts },
          ],
        },
      },
    })
  /** The session is still codex's. */
  const AT_CLAUDE: UseComposerSettingsOptions = {
    ...CONVERSATION,
    agentType: "claude_code",
    composerSource: { source: "claude_code", preview: null },
    conn: ready("gpt-6", "max"),
    connIsForOtherAgent: true,
    starting: false,
  }
  /** Conversation 5's surface: whose settings it shows comes from where the
   *  pick does. */
  function useSurface(connection: UseConnectionReturn) {
    const { composerAgent } = useConversationAgents(5, "codex")
    return useComposerSettings(
      composerAgent === "codex"
        ? { ...CONVERSATION, conn: connection }
        : AT_CLAUDE
    )
  }
  const switches = vi.mocked(switchSource)

  beforeEach(() => {
    switches.mockImplementation(async ({ to, model, start }) => ({
      conversation_id: 5,
      instance: "codex",
      next: { instance: to, model, start },
    }))
  })

  it("is shown on what the conversation last had there", () => {
    claudeSeen()
    goesToClaude(
      {},
      { model: "haiku", start: { mode: "ask", options: { effort: "low" } } }
    )
    const { result } = show(AT_CLAUDE)
    expect(shown(result)).toEqual({
      mode: "ask",
      model: "haiku",
      effort: "low",
    })
    expect(result.current.modes?.available_modes).toEqual(CLAUDE_MODES)
  })

  it("is shown as a new conversation where it never was, but in the mode the backend names", () => {
    claudeSeen()
    goesToClaude({}, { start: { mode: "ask" } })
    const { result } = show(AT_CLAUDE)
    expect(shown(result)).toEqual({
      mode: "ask",
      model: "opus",
      effort: "high",
    })
  })

  it("is shown on the user's defaults only where they went along", () => {
    claudeSeen()
    saveConfigPreference("claude_code", "model", "haiku")
    goesToClaude({}, { start: { mode: "ask" } })
    const { result } = show(AT_CLAUDE)
    expect(shown(result)).toMatchObject({ model: "", effort: "high" })
    act(() => goesToClaude({ model: "haiku" }, { start: { mode: "ask" } }))
    expect(shown(result)).toMatchObject({ model: "haiku", effort: "high" })
  })

  it("leaves the mode to the user where nobody names one", () => {
    claudeSeen()
    goesToClaude({}, { asks_mode: true })
    const { result } = show(AT_CLAUDE)
    expect(result.current.selectedModeId).toBeNull()
    expect(result.current.modes?.available_modes).toEqual(CLAUDE_MODES)
  })

  it("takes a change into the pick, and nothing the user didn't set", async () => {
    claudeSeen()
    goesToClaude({}, { model: "opus", start: { mode: "ask" } })
    const { result } = show(AT_CLAUDE)
    act(() => result.current.changeOption("effort", "xhigh"))
    expect(shown(result)).toMatchObject({ model: "opus", effort: "xhigh" })
    await waitFor(() =>
      expect(switches).toHaveBeenLastCalledWith(
        expect.objectContaining({
          to: "claude_code",
          when: "next_message",
          model: undefined,
          start: { options: { effort: "xhigh" } },
        })
      )
    )
    await act(async () => {
      result.current.changeMode("full")
      result.current.changeOption("model", "haiku")
    })
    await waitFor(() =>
      expect(switches).toHaveBeenLastCalledWith(
        expect.objectContaining({
          model: "haiku",
          start: { mode: "full", options: { effort: "xhigh" } },
        })
      )
    )
    expect(shown(result)).toEqual({
      mode: "full",
      model: "haiku",
      effort: "xhigh",
    })
    // The session there is has nothing to do with it, nor have new ones.
    expect(setConfigOption).not.toHaveBeenCalled()
    expect(setComposerMode).not.toHaveBeenCalled()
    expect(useHeldPicksStore.getState().picks).toEqual({})
    expect(getSavedPrefsForConnect("claude_code").configValues).toBeNull()
  })

  it("is as it was, with the reason, when a change doesn't take", async () => {
    claudeSeen()
    goesToClaude({}, { start: { mode: "ask" } })
    switches.mockRejectedValue({
      code: "source_not_switched",
      params: { to: "claude_code", message: "It was removed" },
    })
    const { result } = show(AT_CLAUDE)
    await act(async () => result.current.changeOption("effort", "low"))
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledExactlyOnceWith("staysFailed", {
        description: "It was removed",
      })
    )
    expect(shown(result)).toMatchObject({ effort: "high" })
  })

  it("is asked what it offers when it was never seen here", async () => {
    vi.mocked(describeAgentOptions).mockResolvedValue({
      modes: { current_mode_id: "full", available_modes: CLAUDE_MODES },
      config_options: claudeOptions("opus", "high"),
      available_commands: [],
    })
    goesToClaude({}, { start: { mode: "ask" } })
    const { result } = show(AT_CLAUDE)
    expect(result.current.loading).toBe(true)
    await waitFor(() =>
      expect(shown(result)).toEqual({
        mode: "ask",
        model: "opus",
        effort: "high",
      })
    )
    expect(result.current.loading).toBe(false)
    expect(describeAgentOptions).toHaveBeenCalledExactlyOnceWith(
      "claude_code",
      "/repo",
      null,
      "claude_code",
      true
    )
  })

  it("takes in a message what that agent does, not the one before", async () => {
    const takes = (image: boolean) => ({
      image,
      audio: false,
      embedded_context: false,
    })
    const taken = ({ current }: Shown) => current.promptCapabilities.image
    claudeSeen()
    goesToClaude({}, { start: { mode: "ask" } })
    const codex = ready("gpt-6", "max", { promptCapabilities: takes(true) })
    const { result, rerender } = show({ ...AT_CLAUDE, conn: codex })
    // Nobody has said of claude yet.
    expect(taken(result)).toBe(false)
    act(() =>
      rememberAgentOptions("claude_code", "claude_code", {
        modes: CLAUDE_MODES,
        options: claudeOptions("opus", "high"),
        prompt: takes(true),
      })
    )
    rerender({
      ...AT_CLAUDE,
      conn: { ...codex, promptCapabilities: takes(false) },
    })
    expect(taken(result)).toBe(true)
    // Its own session has the last word.
    await act(async () =>
      rerender({
        ...AT_CLAUDE,
        conn: {
          ...codex,
          agentType: "claude_code",
          promptCapabilities: takes(false),
        },
        connIsForOtherAgent: false,
      })
    )
    expect(taken(result)).toBe(false)
  })

  describe("a press of send with an attachment", () => {
    const send = vi.fn()
    const images = { image: true, audio: false, embedded_context: false }
    const offers = {
      modes: null,
      config_options: claudeOptions("opus", "high"),
      available_commands: [],
      prompt_capabilities: images,
    }
    const press = ({ current }: Shown) =>
      act(() => current.onAttachmentsHeld?.(send))

    it.each([
      ["it is known what the agent takes", async () => offers, images],
      [
        "that can't be found out",
        () => Promise.reject(new Error("offline")),
        { ...images, image: false },
      ],
    ])("goes out by itself once %s", async (_, describes, takes) => {
      vi.mocked(describeAgentOptions).mockImplementation(describes)
      goesToClaude({}, { start: { mode: "ask" } })
      const { result } = show(AT_CLAUDE)
      press(result)
      press(result)
      expect(send).not.toHaveBeenCalled()
      await waitFor(() => expect(send).toHaveBeenCalledOnce())
      expect(result.current.onAttachmentsHeld).toBeUndefined()
      expect(result.current.promptCapabilities).toEqual(takes)
    })

    it("goes to no other source than it was for", () => {
      const personal = "claude_code@personal"
      goesToClaude({}, { start: { mode: "ask" } })
      const { result, rerender } = show(AT_CLAUDE)
      press(result)
      act(() =>
        rememberAgentOptions("claude_code", personal, {
          modes: CLAUDE_MODES,
          options: claudeOptions("opus", "high"),
          prompt: images,
        })
      )
      rerender({
        ...AT_CLAUDE,
        composerSource: { source: personal, preview: null },
      })
      expect(result.current.onAttachmentsHeld).toBeUndefined()
      expect(send).not.toHaveBeenCalled()
    })

    it("doesn't wait where the agent was seen before", () => {
      claudeSeen()
      goesToClaude({}, { start: { mode: "ask" } })
      expect(show(AT_CLAUDE).result.current.onAttachmentsHeld).toBeUndefined()
    })
  })

  it("has the commands and the attachments of one never seen here from its answer", async () => {
    const images = { image: true, audio: false, embedded_context: true }
    vi.mocked(describeAgentOptions).mockResolvedValue({
      modes: null,
      config_options: claudeOptions("opus", "high"),
      available_commands: [{ name: "review", description: "Reviews" }],
      prompt_capabilities: images,
    })
    goesToClaude({}, { start: { mode: "ask" } })
    const { result } = show({ ...AT_CLAUDE, workingDir: "/probed" })
    await waitFor(() =>
      expect(result.current.promptCapabilities).toEqual(images)
    )
    expect(getLastAdvertisedCommands("claude_code", "/probed")).toEqual([
      { name: "review" },
    ])
  })

  it("takes the user's model and effort along once it has said that it has them", async () => {
    vi.mocked(describeAgentOptions).mockResolvedValue({
      modes: { current_mode_id: "full", available_modes: CLAUDE_MODES },
      config_options: claudeOptions("opus", "high"),
      available_commands: [],
    })
    saveConfigPreference("claude_code", "model", "haiku")
    saveConfigPreference("claude_code", "effort", "low")
    goesToClaude({}, { start: { mode: "ask" } })
    const { result } = show(AT_CLAUDE)
    await waitFor(() =>
      expect(switches).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({
          to: "claude_code",
          when: "next_message",
          model: "haiku",
          start: { options: { effort: "low" } },
        })
      )
    )
    await waitFor(() =>
      expect(shown(result)).toEqual({
        mode: "ask",
        model: "haiku",
        effort: "low",
      })
    )
  })

  it.each<[string, Partial<NextPick>, number]>([
    ["and takes them along", {}, 1],
    ["but not over what the user set", { model: "opus" }, 0],
  ])(
    "hears from another conversation that it has them, %s",
    async (_, set, times) => {
      // This one's own question is never answered.
      vi.mocked(describeAgentOptions).mockReturnValue(new Promise(() => {}))
      saveConfigPreference("claude_code", "model", "haiku")
      goesToClaude(set, { start: { mode: "ask" } })
      const { result } = show(AT_CLAUDE)
      expect(result.current.loading).toBe(true)
      await act(async () => claudeSeen())
      await waitFor(() =>
        expect(shown(result)).toMatchObject({ model: set.model ?? "haiku" })
      )
      expect(switches).toHaveBeenCalledTimes(times)
    }
  )

  it("leaves a pick for the agent it is with waiting, for when it is taken back", async () => {
    seen()
    claudeSeen()
    lastRanWith({ mode: "auto", options: { model: "gpt-6", effort: "high" } })
    const { result, rerender } = renderHook(useSurface, {
      initialProps: conn(),
    })
    act(() => result.current.changeOption("effort", "low"))
    act(() => goesToClaude({}, { start: { mode: "ask" } }))
    expect(shown(result)).toMatchObject({ effort: "high" })
    expect(result.current.holding).toBe(false)

    switches.mockResolvedValue({ conversation_id: 5, instance: "codex" })
    await act(async () => void (await takeAgentPickBack(5)))
    await act(async () => rerender(ready("gpt-6", "high")))
    expect(setConfigOption).toHaveBeenCalledExactlyOnceWith("effort", "low")
  })

  it("has the conversation without anything of the one before, once it went there", () => {
    claudeSeen()
    noteConversationSettings(5, "codex", { options: { model: "gpt-6" } })
    act(() =>
      useConversationSourceStore.setState({
        sources: { 5: { conversation_id: 5, instance: "claude_code" } },
      })
    )
    const { result } = show({ ...AT_CLAUDE, conn: conn() })
    expect(shown(result)).toEqual({ mode: null, model: "", effort: "" })
  })
})

it("goes to a connection that was up before the one it was set on let go", async () => {
  const { result, rerender } = show({ ...DRAFT, conn: conn() })
  act(() => result.current.changeOption("effort", "low"))
  const answer = slowSet()
  rerender({ ...DRAFT, conn: ready("gpt-6", "high") })
  rerender({
    ...DRAFT,
    conn: ready("gpt-6", "high", { connectionId: "conn-2" }),
  })
  expect(setConfigOption).toHaveBeenCalledTimes(1)
  await answer(false)
  expect(setConfigOption).toHaveBeenCalledTimes(2)
  expect(result.current.holding).toBe(false)
})

it("changes nothing once the first message is on its way", () => {
  const { result } = show({
    ...DRAFT,
    conn: ready("gpt-6", "high", { selectorsLocked: true }),
  })
  act(() => {
    result.current.changeOption("effort", "low")
    result.current.changeMode("plan")
  })
  expect(setConfigOption).not.toHaveBeenCalled()
  expect(setModeId).not.toHaveBeenCalled()
  expect(shown(result)).toMatchObject({ mode: "auto", effort: "high" })
})
