import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { ConversationSource } from "@/lib/agent-contract"
import {
  getConversationSource,
  setConversationStays,
  switchSource,
} from "@/lib/api/conversation-source"
import {
  CONVERSATION_SOURCE_CHANGED_EVENT,
  SOURCES_CHANGED_EVENT,
} from "@/lib/api/sources"
import { subscribe } from "@/lib/platform"

import {
  noteSourceRefusal,
  resetSourceRefusalsForTest,
  useSourceRefusalsStore,
} from "./source-refusals-store"
import {
  changeConversationStays,
  noteConversationSettings,
  resetConversationSourcesForTest,
  switchConversationSource,
  useConversationSource,
  useConversationSourceStore,
} from "./conversation-source-store"

vi.mock("@/lib/api/conversation-source", () => ({
  getConversationSource: vi.fn(),
  setConversationStays: vi.fn(),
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
      noteConversationSettings(5, {
        mode: "auto",
        next_mode: undefined,
        options: { model: "gpt-6" },
      })
    )
    expect(held()).toBe(before)

    const settings = { mode: "auto", options: { model: "mini" } }
    act(() => noteConversationSettings(5, settings))
    expect(held()).toEqual(on("codex", { settings }))
  })

  it("says nothing of a conversation that isn't read yet", () => {
    noteConversationSettings(5, { mode: "auto" })
    expect(held()).toBeUndefined()
  })
})
