import { act, cleanup, renderHook } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { UseConnectionReturn } from "@/hooks/use-connection"
import type { ConfigOption, ConversationSettings } from "@/lib/agent-contract"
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
  runtimeConversationId: 5,
  conn: conn(),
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
  let answer: (taken: boolean) => void = () => {}
  setConfigOption.mockImplementationOnce(
    () => new Promise<boolean>((resolve) => (answer = resolve))
  )
  return (taken: boolean) => act(async () => answer(taken))
}

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  resetKnownAgentOptionsForTest()
  resetHeldPicksForTest()
  resetConversationRuntimeStore()
  useConversationSourceStore.setState({ sources: {} })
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
    act(() => noteConversationSettings(5, { options: { model: "gpt-6" } }))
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
    show({ ...DRAFT, conn: ready("mini", "low") })
    expect(getKnownAgentOptions("codex", "codex")).toBeNull()
    const known = getKnownAgentOptions("codex", "codex@work")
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
