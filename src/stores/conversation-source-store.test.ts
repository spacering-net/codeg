import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type {
  AgentSwitchOptions,
  ConversationSource,
  SwitchStart,
} from "@/lib/agent-contract"
import {
  getAgentSwitchOptions,
  getConversationSource,
  setConversationStays,
  settleAgentSwitch,
  switchSource,
} from "@/lib/api/conversation-source"
import {
  CONVERSATION_SOURCE_CHANGED_EVENT,
  SOURCES_CHANGED_EVENT,
} from "@/lib/api/sources"
import {
  rememberAgentOptions,
  resetKnownAgentOptionsForTest,
} from "@/lib/known-agent-options"
import { getKnownConversationSettings } from "@/lib/known-conversation-settings"
import { subscribe } from "@/lib/platform"
import { saveConfigPreference } from "@/lib/selector-prefs-storage"
import type { SessionConfigOptionInfo } from "@/lib/types"

import {
  noteSourceRefusal,
  resetSourceRefusalsForTest,
  useSourceRefusalsStore,
} from "./source-refusals-store"
import {
  addDefaultsToPick,
  agentOfNextMessage,
  changeAgentPick,
  changeConversationStays,
  noteAgentFound,
  noteConversationSettings,
  pickAgent,
  readAgentOptions,
  resetConversationSourcesForTest,
  settleConversationAgent,
  switchConversationSource,
  switchOfNextMessage,
  takeAgentPickBack,
  useConversationSource,
  useConversationSourceStore,
} from "./conversation-source-store"

vi.mock("@/lib/api/conversation-source", () => ({
  getAgentSwitchOptions: vi.fn(),
  getConversationSource: vi.fn(),
  setConversationStays: vi.fn(),
  settleAgentSwitch: vi.fn(),
  switchSource: vi.fn(),
}))
vi.mock("@/lib/platform", () => ({
  subscribe: vi.fn(),
  onTransportReconnect: () => null,
}))

const reads = vi.mocked(getConversationSource)
const handlers = new Map<string, (payload: unknown) => void>()

function on(
  instance: string,
  more: Partial<ConversationSource> = {}
): ConversationSource {
  return { conversation_id: 5, instance, ...more }
}

const say = (event: string, payload: unknown) =>
  act(async () => handlers.get(event)?.(payload))
const held = () => useConversationSourceStore.getState().sources[5]

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
  resetKnownAgentOptionsForTest()
  resetConversationSourcesForTest()
  handlers.clear()
  vi.mocked(subscribe).mockImplementation(async (event, handler) => {
    handlers.set(event, handler as (payload: unknown) => void)
    return () => handlers.delete(event)
  })
  reads.mockResolvedValue(on("codex"))
})
afterEach(() => cleanup())

/** A surface showing the conversation, once it is read. */
async function shown() {
  const view = renderHook(() => useConversationSource(5))
  await waitFor(() => expect(view.result.current).not.toBeNull())
  return view
}

describe("useConversationSource", () => {
  it("asks for nothing in a draft", () => {
    const { result } = renderHook(() => useConversationSource(null))
    expect(result.current).toBeNull()
    expect(reads).not.toHaveBeenCalled()
    expect(subscribe).not.toHaveBeenCalled()
  })

  it("reads once however many surfaces show it", async () => {
    await shown()
    await shown()
    expect(reads).toHaveBeenCalledTimes(1)
  })

  it("reads again when the conversation's changed, for the one shown", async () => {
    const { result } = await shown()
    reads.mockResolvedValue(on("codex@work"))
    await say(CONVERSATION_SOURCE_CHANGED_EVENT, { conversation_id: 6 })
    expect(reads).toHaveBeenCalledTimes(1)
    await say(CONVERSATION_SOURCE_CHANGED_EVENT, { conversation_id: 5 })
    await waitFor(() => expect(result.current).toEqual(on("codex@work")))
  })

  it("reads again when the agent's own list changed, which says whether it can go on", async () => {
    const { result } = await shown()
    reads.mockResolvedValue(on("codex", { gone: "turned_off" }))
    await say(SOURCES_CHANGED_EVENT, { kind: "claude_code" })
    expect(reads).toHaveBeenCalledTimes(1)
    await say(SOURCES_CHANGED_EVENT, { kind: "codex" })
    await waitFor(() => expect(result.current?.gone).toBe("turned_off"))
  })

  it("stops listening with the last surface", async () => {
    const view = await shown()
    expect(handlers.size).toBe(2)
    view.unmount()
    expect(handlers.size).toBe(0)
  })

  it("keeps what it had when a read fails", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const { result } = await shown()
    reads.mockRejectedValue(new Error("offline"))
    await say(CONVERSATION_SOURCE_CHANGED_EVENT, { conversation_id: 5 })
    await waitFor(() => expect(warn).toHaveBeenCalled())
    expect(result.current).toEqual(on("codex"))
    warn.mockRestore()
  })
})

describe("switchConversationSource", () => {
  const input = {
    conversationId: 5,
    to: "codex@work",
    when: "now" as const,
  }

  it("takes the answer over a read that was asked for before", async () => {
    await shown()
    let answer: (source: ConversationSource) => void = () => {}
    reads.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    await say(CONVERSATION_SOURCE_CHANGED_EVENT, { conversation_id: 5 })
    vi.mocked(switchSource).mockResolvedValue(on("codex@work"))
    await act(() => switchConversationSource(input))
    expect(switchSource).toHaveBeenCalledWith(input)
    await act(async () => answer(on("codex")))
    expect(held()).toEqual(on("codex@work"))
  })

  it("leaves the conversation where it was when it fails", async () => {
    await shown()
    vi.mocked(switchSource).mockRejectedValue(new Error("no"))
    await expect(switchConversationSource(input)).rejects.toThrow("no")
    expect(held()).toEqual(on("codex"))
  })

  it("settles a refused first message, once it went through", async () => {
    resetSourceRefusalsForTest()
    noteSourceRefusal(5, { code: "source_ask", candidates: ["codex@work"] })
    const refused = () => useSourceRefusalsStore.getState().refused[5]
    vi.mocked(switchSource).mockRejectedValueOnce(new Error("no"))
    await expect(switchConversationSource(input)).rejects.toThrow("no")
    expect(refused()).toBeDefined()
    vi.mocked(switchSource).mockResolvedValue(on("codex@work"))
    await act(() => switchConversationSource(input))
    expect(refused()).toBeUndefined()
  })
})

describe("picking another agent", () => {
  const switches = vi.mocked(switchSource)
  const wished = () => useConversationSourceStore.getState().wishes[5]
  const options: AgentSwitchOptions = {
    agents: [
      { agent: "claude_code", instance: "claude_code@work", carried: "recent" },
      { agent: "gemini" },
      { agent: "pi", instance: "pi", carried: "recent" },
    ],
  }

  beforeEach(() => {
    vi.mocked(getAgentSwitchOptions).mockResolvedValue(options)
    // The backend notes the pick; the agent in use takes it back.
    switches.mockImplementation(async ({ to, model, start }) => {
      const next = { instance: to, model, start }
      return on("codex", to === "codex" ? {} : { next })
    })
  })

  /** Holds the backend's answers back until each is let go. */
  function heldBack() {
    const answers: Array<() => void> = []
    switches.mockImplementation(
      ({ to }) =>
        new Promise((resolve) => {
          const next = { instance: to }
          answers.push(() =>
            resolve(on("codex", to === "codex" ? {} : { next }))
          )
        })
    )
    return answers
  }

  it("shows it before the backend has answered, and then what that says", async () => {
    await shown()
    await readAgentOptions(5)
    const answers = heldBack()
    const done = pickAgent(5, { agent: "claude_code" })
    expect(wished()).toMatchObject({ agent: "claude_code" })
    await waitFor(() => expect(answers).toHaveLength(1))
    expect(switches).toHaveBeenCalledWith(
      expect.objectContaining({
        to: "claude_code@work",
        when: "next_message",
        stopBackgroundWork: false,
      })
    )
    answers[0]()
    await expect(done).resolves.toEqual({ type: "picked" })
    expect(wished()).toBeUndefined()
    expect(held()?.next?.instance).toBe("claude_code@work")
  })

  it("finds out which source it goes on with when that isn't read yet", async () => {
    await shown()
    await pickAgent(5, { agent: "pi" })
    expect(switches.mock.calls[0]?.[0].to).toBe("pi")
  })

  it("says when the agent has nothing to run on", async () => {
    await shown()
    await expect(pickAgent(5, { agent: "gemini" })).resolves.toEqual({
      type: "not_ready",
    })
    expect(switches).not.toHaveBeenCalled()
    expect(wished()).toBeUndefined()
  })

  it("sends only the last of several clicks after the one under way", async () => {
    await shown()
    await readAgentOptions(5)
    const answers = heldBack()
    const first = pickAgent(5, { agent: "claude_code" })
    await waitFor(() => expect(answers).toHaveLength(1))
    const second = takeAgentPickBack(5)
    const third = pickAgent(5, { agent: "pi" })
    await expect(second).resolves.toEqual({ type: "replaced" })
    expect(wished()?.agent).toBe("pi")
    answers[0]()
    await expect(first).resolves.toEqual({ type: "replaced" })
    // The answer to the first doesn't show for a moment.
    expect(wished()?.agent).toBe("pi")
    await waitFor(() => expect(answers).toHaveLength(2))
    answers[1]()
    await expect(third).resolves.toEqual({ type: "picked" })
    expect(switches.mock.calls.map(([input]) => input.to)).toEqual([
      "claude_code@work",
      "pi",
    ])
    expect(held()?.next?.instance).toBe("pi")
  })

  it("is back where it was when the backend refuses", async () => {
    await shown()
    const refusal = { code: "source_not_switched", params: { to: "pi" } }
    switches.mockRejectedValue(refusal)
    await expect(pickAgent(5, { agent: "pi" })).resolves.toEqual({
      type: "failed",
      error: refusal,
    })
    expect(wished()).toBeUndefined()
    expect(held()).toEqual(on("codex"))
  })

  it("takes it back by naming the source in use", async () => {
    reads.mockResolvedValue(on("codex@work", { next: { instance: "pi" } }))
    await shown()
    switches.mockResolvedValue(on("codex@work"))
    await expect(takeAgentPickBack(5)).resolves.toEqual({ type: "picked" })
    expect(switches.mock.calls[0]?.[0].to).toBe("codex@work")
    expect(held()?.next).toBeUndefined()
  })

  it("sends what the user set for it, one thing over the other", async () => {
    await shown()
    await pickAgent(5, { agent: "pi" })
    await changeAgentPick(5, { mode: "ask" })
    await changeAgentPick(5, { options: { effort: "high" } })
    await changeAgentPick(5, { options: { fast: "true" }, model: "opus" })
    expect(switches.mock.calls[0]?.[0]).toMatchObject({ start: undefined })
    expect(switches).toHaveBeenLastCalledWith(
      expect.objectContaining({
        to: "pi",
        model: "opus",
        start: { mode: "ask", options: { effort: "high", fast: "true" } },
      })
    )
  })

  it("keeps that for another source of the agent, but for the model", async () => {
    await shown()
    await pickAgent(5, { agent: "pi" })
    await changeAgentPick(5, { mode: "ask", model: "opus" })
    await pickAgent(5, { agent: "pi", instance: "pi@work" })
    expect(switches).toHaveBeenLastCalledWith(
      expect.objectContaining({
        to: "pi@work",
        model: undefined,
        start: { mode: "ask" },
      })
    )
    // Another agent begins on its own.
    await pickAgent(5, { agent: "claude_code" })
    expect(switches).toHaveBeenLastCalledWith(
      expect.objectContaining({ to: "claude_code@work", start: undefined })
    )
  })

  describe("of an agent the user has defaults for", () => {
    const select = (
      id: string,
      category: string,
      values: string[]
    ): SessionConfigOptionInfo => ({
      id,
      name: id,
      category,
      kind: {
        type: "select",
        current_value: values[0],
        options: values.map((value) => ({ value, name: value })),
        groups: [],
      },
    })
    const listed = (start: SwitchStart, model?: string) =>
      vi.mocked(getAgentSwitchOptions).mockResolvedValue({
        agents: [{ agent: "pi", instance: "pi", start, model }],
      })

    /** What pi offers is known here. */
    const knowsPi = () =>
      rememberAgentOptions("pi", "pi", {
        modes: [],
        options: [
          select("mode", "mode", ["ask", "full"]),
          select("model", "model", ["opus", "mini"]),
          select("effort", "thought_level", ["low", "high"]),
          select("allow_all", "other", ["on", "off"]),
        ],
      })

    beforeEach(() => {
      saveConfigPreference("pi", "mode", "full")
      saveConfigPreference("pi", "model", "mini")
      saveConfigPreference("pi", "effort", "high")
      saveConfigPreference("pi", "allow_all", "on")
    })

    it("sends their model and effort, but nothing that lets it do more unasked", async () => {
      knowsPi()
      listed({ mode: "ask" })
      await shown()
      await pickAgent(5, { agent: "pi" })
      expect(switches).toHaveBeenLastCalledWith(
        expect.objectContaining({
          model: "mini",
          start: { options: { effort: "high" } },
        })
      )
      await changeAgentPick(5, { options: { effort: "low" }, model: "opus" })
      expect(switches).toHaveBeenLastCalledWith(
        expect.objectContaining({
          model: "opus",
          start: { options: { effort: "low" } },
        })
      )
    })

    it("adds them to a pick made before anybody knew whether it has them", async () => {
      listed({ mode: "ask" })
      await shown()
      await pickAgent(5, { agent: "pi" })
      expect(held()?.next).toEqual({ instance: "pi" })
      knowsPi()
      await addDefaultsToPick(5, "pi")
      expect(held()?.next).toEqual({
        instance: "pi",
        model: "mini",
        start: { options: { effort: "high" } },
      })
    })

    it("adds none to what the user has set since, nor once the pick is gone", async () => {
      listed({ mode: "ask" })
      await shown()
      await pickAgent(5, { agent: "pi" })
      await changeAgentPick(5, { model: "opus" })
      knowsPi()
      switches.mockClear()
      await addDefaultsToPick(5, "pi")
      expect(switches).not.toHaveBeenCalled()
      await takeAgentPickBack(5)
      switches.mockClear()
      await addDefaultsToPick(5, "pi")
      expect(switches).not.toHaveBeenCalled()
    })

    it("sends none where the conversation has its own from before", async () => {
      knowsPi()
      listed({ options: { effort: "low" } }, "opus")
      await shown()
      await pickAgent(5, { agent: "pi" })
      expect(switches).toHaveBeenLastCalledWith(
        expect.objectContaining({ model: undefined, start: undefined })
      )
    })
  })

  it("changes nothing once the pick is gone", async () => {
    await shown()
    await expect(changeAgentPick(5, { mode: "ask" })).resolves.toEqual({
      type: "replaced",
    })
    expect(switches).not.toHaveBeenCalled()
  })

  it("asks once about the work in the background", async () => {
    await shown()
    const tasks = ["pnpm dev"]
    switches.mockImplementation(async ({ to, start, stopBackgroundWork }) => {
      if (!stopBackgroundWork) throw { code: "source_busy", params: { tasks } }
      return on("codex", { next: { instance: to, start } })
    })
    await expect(pickAgent(5, { agent: "pi" })).resolves.toEqual({
      type: "busy",
      tasks: ["pnpm dev"],
    })
    expect(wished()).toBeUndefined()
    await expect(
      pickAgent(5, { agent: "pi", stopBackgroundWork: true })
    ).resolves.toEqual({ type: "picked" })
    // Agreed to for this pick, whatever it begins with.
    await expect(changeAgentPick(5, { mode: "ask" })).resolves.toEqual({
      type: "picked",
    })
    expect(held()?.next?.start).toEqual({ mode: "ask" })
    // Not to what was begun since.
    tasks.push("cargo watch")
    await expect(changeAgentPick(5, { mode: "all" })).resolves.toEqual({
      type: "busy",
      tasks: ["pnpm dev", "cargo watch"],
    })
  })

  describe("once the user agreed to end the work in the background", () => {
    /** Another window changed it: what stands is `source` now. */
    const read = async (source: ConversationSource) => {
      reads.mockResolvedValue(source)
      await say(CONVERSATION_SOURCE_CHANGED_EVENT, { conversation_id: 5 })
      await waitFor(() => expect(held()).toEqual(source))
    }

    beforeEach(async () => {
      switches.mockImplementation(async ({ to, start, stopBackgroundWork }) => {
        if (to === "pi" && !stopBackgroundWork) {
          throw { code: "source_busy", params: { tasks: ["pnpm dev"] } }
        }
        const next = { instance: to, start }
        return on("codex", to === "codex" ? {} : { next })
      })
      await shown()
      await pickAgent(5, { agent: "pi" })
      await pickAgent(5, { agent: "pi", stopBackgroundWork: true })
    })

    it.each([
      ["taken back", () => takeAgentPickBack(5)],
      ["replaced", () => pickAgent(5, { agent: "claude_code" })],
    ])("asks again when that pick was %s", async (_, end) => {
      await expect(end()).resolves.toEqual({ type: "picked" })
      await expect(pickAgent(5, { agent: "pi" })).resolves.toMatchObject({
        type: "busy",
      })
    })

    it("asks again when it was used, also for a pick made elsewhere", async () => {
      await read(on("pi"))
      await read(on("codex", { next: { instance: "pi" } }))
      await expect(changeAgentPick(5, { mode: "ask" })).resolves.toMatchObject({
        type: "busy",
      })
    })

    it("asks again for one made while the pick before was on its way", async () => {
      const answers: Array<() => void> = []
      const { next } = held()!
      switches.mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            answers.push(() => resolve(on("codex", { next })))
          })
      )
      void changeAgentPick(5, { mode: "ask" })
      void takeAgentPickBack(5)
      const again = pickAgent(5, { agent: "pi" })
      await waitFor(() => expect(answers).toHaveLength(1))
      answers[0]()
      await expect(again).resolves.toMatchObject({ type: "busy" })
    })

    it("doesn't send a change again when the pick was taken back elsewhere meanwhile", async () => {
      const refusals: Array<() => void> = []
      const busy = { code: "source_busy", params: { tasks: ["pnpm dev"] } }
      switches.mockImplementationOnce(
        () =>
          new Promise((_, reject) => {
            refusals.push(() => reject(busy))
          })
      )
      const change = changeAgentPick(5, { mode: "ask" })
      await waitFor(() => expect(refusals).toHaveLength(1))
      await read(on("codex"))
      refusals[0]()
      await expect(change).resolves.toEqual({ type: "replaced" })
      expect(switches).toHaveBeenLastCalledWith(
        expect.objectContaining({ stopBackgroundWork: false })
      )
      expect(held()?.next).toBeUndefined()
    })

    it("asks again when it was taken back before a late answer to a change", async () => {
      const answers: Array<() => void> = []
      const next = { instance: "pi", start: { mode: "ask" } }
      switches.mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            answers.push(() => resolve(on("codex", { next })))
          })
      )
      const change = changeAgentPick(5, { mode: "ask" })
      await waitFor(() => expect(answers).toHaveLength(1))
      await read(on("codex"))
      await read(on("codex", { next: { instance: "pi" } }))
      answers[0]()
      await change
      await expect(changeAgentPick(5, { mode: "all" })).resolves.toMatchObject({
        type: "busy",
      })
    })
  })

  it("reads again what there is once the conversation is another agent's", async () => {
    await shown()
    await readAgentOptions(5)
    const agents = () => useConversationSourceStore.getState().agentOptions[5]
    expect(agents()).toEqual(options)
    const beside: AgentSwitchOptions = {
      agents: [{ agent: "codex", instance: "codex", carried: "since_then" }],
    }
    vi.mocked(getAgentSwitchOptions).mockResolvedValue(beside)
    reads.mockResolvedValue(on("pi"))
    await say(CONVERSATION_SOURCE_CHANGED_EVENT, { conversation_id: 5 })
    await waitFor(() => expect(agents()).toEqual(beside))
  })

  it("offers none where the backend doesn't know the question, and keeps them through a failure", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    const agents = () => useConversationSourceStore.getState().agentOptions[5]
    vi.mocked(getAgentSwitchOptions).mockRejectedValueOnce(new Error("404"))
    await readAgentOptions(5)
    expect(agents()).toBeNull()
    await readAgentOptions(5)
    vi.mocked(getAgentSwitchOptions).mockRejectedValueOnce(new Error("offline"))
    await readAgentOptions(5)
    expect(agents()).toEqual(options)
    warn.mockRestore()
  })

  it("keeps the user's word on a message nobody knows the fate of", async () => {
    reads.mockResolvedValue(on("codex", { unsettled: "pi" }))
    await shown()
    vi.mocked(settleAgentSwitch).mockResolvedValue({ source: on("pi") })
    expect(await act(() => settleConversationAgent(5, true))).toBeNull()
    expect(settleAgentSwitch).toHaveBeenCalledWith(5, true)
    expect(held()).toEqual(on("pi"))
  })

  it("has the message for the one who took it back", async () => {
    reads.mockResolvedValue(on("codex", { unsettled: "codex" }))
    await shown()
    const message = { id: "op-1", text: "fix it" }
    vi.mocked(settleAgentSwitch).mockResolvedValue({
      source: on("pi"),
      message,
    })
    expect(await act(() => settleConversationAgent(5, false))).toEqual(message)
    expect(held()).toEqual(on("pi"))
  })

  describe("where a message goes", () => {
    it("is said at once while no pick is being made", async () => {
      await shown()
      expect(agentOfNextMessage(5)).toBeNull()
      await pickAgent(5, { agent: "pi" })
      expect(agentOfNextMessage(5)).toBe("pi")
      // Another source of the agent it is on takes it to none.
      await pickAgent(5, { agent: "codex", instance: "codex@work" })
      expect(held()?.next?.instance).toBe("codex@work")
      expect(agentOfNextMessage(5)).toBeNull()
    })

    it("waits for the last of the picks under way", async () => {
      await shown()
      await readAgentOptions(5)
      const answers = heldBack()
      void pickAgent(5, { agent: "claude_code" })
      const goes = agentOfNextMessage(5)
      await waitFor(() => expect(answers).toHaveLength(1))
      // Another source of the same agent, on another model.
      const instance = "claude_code@home"
      void pickAgent(5, { agent: "claude_code", instance })
      void changeAgentPick(5, { model: "opus" })
      answers[0]()
      await waitFor(() => expect(answers).toHaveLength(2))
      answers[1]()
      await expect(goes).resolves.toBe("claude_code")
      expect(held()?.next?.instance).toBe(instance)
    })

    it.each([
      ["taken back", () => takeAgentPickBack(5)],
      ["replaced by another agent's", () => pickAgent(5, { agent: "pi" })],
    ])("is nowhere when its pick was %s meanwhile", async (_, end) => {
      await shown()
      await readAgentOptions(5)
      const answers = heldBack()
      void pickAgent(5, { agent: "claude_code" })
      const goes = agentOfNextMessage(5)
      await waitFor(() => expect(answers).toHaveLength(1))
      void end()
      answers[0]()
      await waitFor(() => expect(answers).toHaveLength(2))
      answers[1]()
      await expect(goes).rejects.toMatchObject({
        code: "source_not_switched",
        params: { to: "claude_code" },
      })
    })

    it("is nowhere when the pick didn't take", async () => {
      await shown()
      const refusal = { code: "source_not_switched", params: { to: "pi" } }
      switches.mockRejectedValueOnce(refusal)
      void pickAgent(5, { agent: "pi" })
      await expect(agentOfNextMessage(5)).rejects.toEqual(refusal)

      const busy = { code: "source_busy", params: { tasks: ["pnpm dev"] } }
      switches.mockRejectedValueOnce(busy)
      void pickAgent(5, { agent: "pi" })
      await expect(agentOfNextMessage(5)).rejects.toMatchObject(busy)

      void pickAgent(5, { agent: "gemini" })
      await expect(agentOfNextMessage(5)).rejects.toMatchObject({
        code: "source_not_switched",
        params: { to: "gemini" },
      })
    })

    it("is told as the switch it will be, before the pick is through too", async () => {
      await shown()
      await readAgentOptions(5)
      expect(switchOfNextMessage(5)).toBeUndefined()
      const answers = heldBack()
      const done = pickAgent(5, { agent: "claude_code" })
      const coming = {
        from: "codex",
        to: "claude_code@work",
        method: "fresh_with_handoff",
        model: null,
      }
      expect(switchOfNextMessage(5)).toEqual(coming)
      await waitFor(() => expect(answers).toHaveLength(1))
      answers[0]()
      await done
      expect(switchOfNextMessage(5)).toEqual(coming)
    })

    it("isn't told what goes along to a source nobody asked about", async () => {
      await shown()
      const instance = "claude_code@home"
      await pickAgent(5, { agent: "claude_code", instance })
      await changeAgentPick(5, { model: "opus" })
      expect(switchOfNextMessage(5)).toEqual({
        from: "codex",
        to: instance,
        method: null,
        model: "opus",
      })
    })

    it("makes no switch to show within its agent, or where nothing was said", async () => {
      vi.mocked(getAgentSwitchOptions).mockResolvedValue({
        agents: [{ agent: "pi", instance: "pi", carried: "native" }],
      })
      await shown()
      await pickAgent(5, { agent: "codex", instance: "codex@work" })
      expect(switchOfNextMessage(5)).toBeUndefined()
      await pickAgent(5, { agent: "pi" })
      expect(switchOfNextMessage(5)).toBeUndefined()
    })
  })
})

describe("noteAgentFound", () => {
  it("reads the conversation again where another agent was read", async () => {
    await shown()
    noteAgentFound(5, "codex")
    noteAgentFound(6, "pi")
    expect(reads).toHaveBeenCalledTimes(1)
    reads.mockResolvedValue(on("pi"))
    await act(async () => noteAgentFound(5, "pi"))
    expect(reads).toHaveBeenCalledTimes(2)
    expect(held()).toEqual(on("pi"))
  })
})

describe("changeConversationStays", () => {
  it("shows it at once", async () => {
    await shown()
    vi.mocked(setConversationStays).mockResolvedValue()
    let done = Promise.resolve()
    act(() => {
      done = changeConversationStays(5, true)
    })
    expect(held()?.stays).toBe(true)
    await done
    expect(setConversationStays).toHaveBeenCalledWith(5, true)
  })

  it("takes it back when it couldn't be stored", async () => {
    await shown()
    vi.mocked(setConversationStays).mockRejectedValue(new Error("no"))
    await act(async () => {
      await expect(changeConversationStays(5, true)).rejects.toThrow("no")
    })
    expect(held()?.stays).toBe(false)
  })
})

describe("noteConversationSettings", () => {
  it("keeps what the session is set to now, beside what it runs on", async () => {
    reads.mockResolvedValue(
      on("codex", { settings: { mode: "auto", options: { model: "gpt-6" } } })
    )
    await shown()
    const before = held()
    // As the row says: no reader renders for it.
    act(() =>
      noteConversationSettings(5, "codex", {
        mode: "auto",
        next_mode: undefined,
        options: { model: "gpt-6" },
      })
    )
    expect(held()).toBe(before)

    const settings = { mode: "auto", options: { model: "mini" } }
    act(() => noteConversationSettings(5, "codex", settings))
    expect(held()).toEqual(on("codex", { settings }))
  })

  it("keeps those of the agent it went to off the row that isn't read again yet", async () => {
    const settings = { mode: "auto", options: { model: "gpt-6" } }
    reads.mockResolvedValue(on("codex", { settings }))
    await shown()
    const before = held()
    act(() => noteConversationSettings(5, "claude_code", { mode: "plan" }))
    expect(held()).toBe(before)
    expect(getKnownConversationSettings(5, "claude_code")).toEqual({
      mode: "plan",
    })
    expect(getKnownConversationSettings(5, "codex")).toEqual(settings)
  })

  it("says nothing of a conversation that isn't read yet", () => {
    noteConversationSettings(5, "codex", { mode: "auto" })
    expect(held()).toBeUndefined()
  })
})
