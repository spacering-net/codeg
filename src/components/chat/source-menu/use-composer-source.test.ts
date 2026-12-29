import { act, cleanup, renderHook, waitFor } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import type {
  ConversationSource,
  KindSources,
  PickOutcome,
  SessionView,
} from "@/lib/agent-contract"
import { getConversationSource } from "@/lib/api/conversation-source"
import { listSources, previewSource } from "@/lib/api/sources"
import type { DbConversationSummary, FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import { resetConversationSourcesForTest } from "@/stores/conversation-source-store"
import {
  resetDraftSourcesForTest,
  setDraftSource,
  useDraftSourcesStore,
} from "@/stores/draft-sources-store"
import {
  noteSourceRefusal,
  resetSourceRefusalsForTest,
} from "@/stores/source-refusals-store"
import { refreshSources, resetSourcesForTest } from "@/stores/sources-store"

import {
  useComposerSource,
  type UseComposerSourceOptions,
} from "./use-composer-source"

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
  previewSource: vi.fn(),
}))
vi.mock("@/lib/api/conversation-source", () => ({
  getConversationSource: vi.fn(),
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async () => () => {}),
  onTransportReconnect: () => null,
}))

const OWN = testSource("claude_code")
const WORK = testSource("claude_code@work", "Work")
const OFF = testSource("claude_code@off", "Off", { enabled: false })
const CODEX = testSources("codex", [testSource("codex")])

/** The backend's sources, as the window holds them. */
async function serve(sources = [OWN, WORK, OFF], more?: Partial<KindSources>) {
  vi.mocked(listSources).mockResolvedValue([
    testSources("claude_code", sources, more),
    CODEX,
  ])
  await act(() => refreshSources())
}

const DRAFT: UseComposerSourceOptions = {
  contextKey: "tab-1",
  agentType: "claude_code",
  folderId: null,
  conversationId: null,
  loadedRow: null,
  runtimeConversationId: -1,
  locked: false,
}
const OPEN = { ...DRAFT, conversationId: 5, runtimeConversationId: 5 }

/** A mounted composer. */
async function composer(options: UseComposerSourceOptions = DRAFT) {
  const view = renderHook((props) => useComposerSource(props), {
    initialProps: options,
  })
  // What it reads as it mounts.
  await act(async () => {})
  return view
}

function row(more: Partial<DbConversationSummary> = {}) {
  return { id: 5, kind: "regular", ...more } as DbConversationSummary
}

const list = (...conversations: DbConversationSummary[]) =>
  act(() => useAppWorkspaceStore.setState({ conversations }))

/** The backend's word on conversation 5. */
function answers(source: Partial<ConversationSource> | null) {
  const read = vi.mocked(getConversationSource)
  if (!source) read.mockRejectedValue(new Error("offline"))
  else {
    read.mockResolvedValue({
      conversation_id: 5,
      instance: "claude_code",
      ...source,
    })
  }
}

const says = (id: number, session: Partial<SessionView>) =>
  act(() =>
    useConversationRuntimeStore
      .getState()
      .actions.setTranscript(
        id,
        transcriptFromSnapshot(
          { seq: 1, session: session as SessionView },
          "conn-1"
        )
      )
  )

const picks = () => useDraftSourcesStore.getState().picks

beforeEach(async () => {
  vi.clearAllMocks()
  vi.spyOn(console, "warn").mockImplementation(() => {})
  resetSourcesForTest()
  resetDraftSourcesForTest()
  resetConversationSourcesForTest()
  resetSourceRefusalsForTest()
  resetConversationRuntimeStore()
  useAppWorkspaceStore.setState({ allFolders: [], conversations: [] })
  answers(null)
  await serve()
})
afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe("a draft without a pick", () => {
  it("shows what the rules pick, and leaves the pick to the backend", async () => {
    const { result } = await composer()
    expect(result.current).toMatchObject({
      source: "claude_code",
      agentInstance: undefined,
      hold: null,
      held: false,
      menu: {
        conversationId: null,
        value: "claude_code",
        reason: { type: "rule", rule: "in_order" },
      },
    })
  })

  it.each<[string, PickOutcome]>([
    ["asked", { type: "ask_user", candidates: ["claude_code@work"] }],
    ["without any", { type: "no_source", why: { type: "sign_in_needed" } }],
  ])("starts nothing while the user has to be %s", async (_, next) => {
    await serve([OWN, WORK], { next })
    const { result } = await composer()
    expect(result.current).toMatchObject({
      source: null,
      preview: next,
      hold: null,
      held: true,
    })
  })

  it("asks what the folder starts on where it is limited", async () => {
    useAppWorkspaceStore.setState({
      allFolders: [
        {
          id: 1,
          parent_id: null,
          source_limits: { claude_code: ["claude_code@work"] },
        },
      ] as unknown as FolderDetail[],
    })
    vi.mocked(previewSource).mockResolvedValue({
      type: "picked",
      instance: "claude_code@work",
      reason: { type: "only" },
    })
    const { result, rerender } = await composer({ ...DRAFT, folderId: 1 })
    expect(previewSource).toHaveBeenCalledWith("claude_code", 1)
    await waitFor(() => expect(result.current.source).toBe("claude_code@work"))
    expect(result.current.menu.limits).toEqual(["claude_code@work"])
    // One picked by hand that the folder doesn't use waits for another.
    act(() => setDraftSource("tab-1", "claude_code"))
    expect(result.current.hold).toBe("not_in_this_folder")
    // Out of the folder, what the agent starts on anywhere.
    act(() => resetDraftSourcesForTest())
    rerender(DRAFT)
    expect(result.current.source).toBe("claude_code")
  })

  it("says what its session is on once the first message is on its way", async () => {
    const { result, rerender } = await composer()
    says(-1, {
      instance: "claude_code@work",
      picked: { type: "rule", rule: "most_left" },
    })
    // Opened for its models: the backend picks again for the message.
    expect(result.current.source).toBe("claude_code")
    rerender({ ...DRAFT, locked: true })
    expect(result.current.menu).toMatchObject({
      value: "claude_code@work",
      reason: { type: "rule", rule: "most_left" },
      locked: true,
    })
  })
})

describe("a draft's pick", () => {
  it("is what it starts on", async () => {
    const { result } = await composer()
    act(() => result.current.menu.onPick?.("claude_code@work"))
    expect(result.current).toMatchObject({
      source: "claude_code@work",
      agentInstance: "claude_code@work",
      held: false,
      menu: { value: "claude_code@work", reason: { type: "by_hand" } },
    })
  })

  it("is passed over for another agent", async () => {
    setDraftSource("tab-1", "claude_code@work")
    const { result } = await composer({ ...DRAFT, agentType: "codex" })
    expect(result.current.source).toBe("codex")
    expect(result.current.agentInstance).toBeUndefined()
  })

  it("stays when it can't be used any more, until the user picks another", async () => {
    setDraftSource("tab-1", "claude_code@work")
    const { result } = await composer()
    expect(result.current.held).toBe(false)
    await serve([OWN])
    expect(result.current).toMatchObject({
      source: "claude_code@work",
      agentInstance: "claude_code@work",
      hold: "removed",
      held: true,
      menu: { gone: "removed" },
    })
    act(() => result.current.menu.onPick?.("claude_code"))
    expect(result.current).toMatchObject({
      source: "claude_code",
      hold: null,
      held: false,
    })
  })

  it("isn't taken back once the first message is on its way", async () => {
    setDraftSource("tab-1", "claude_code@off")
    const { result, rerender } = await composer()
    expect(result.current.hold).toBe("turned_off")
    rerender({ ...DRAFT, locked: true })
    expect(result.current).toMatchObject({ hold: null, held: false })
  })

  it("goes with a closed draft, and outlives a remount of an open one", async () => {
    let open = true
    const options = { ...DRAFT, isDraftOpen: () => open }
    setDraftSource("tab-1", "claude_code@work")
    const first = await composer(options)
    first.unmount()
    expect(picks()).toEqual({ "tab-1": "claude_code@work" })
    const second = await composer(options)
    expect(second.result.current.source).toBe("claude_code@work")
    open = false
    second.unmount()
    expect(picks()).toEqual({})
  })
})

describe("a conversation whose next message goes to another agent", () => {
  const onPick = vi.fn()
  const NEXT = "claude_code@work"
  const GOES = { ...OPEN, nextAgent: { instance: NEXT, onPick } }

  it("shows the source picked there, as a draft's", async () => {
    answers({ instance: "codex", next: { instance: NEXT }, stays: true })
    const { result } = await composer(GOES)
    await waitFor(() => expect(result.current.menu.stays).toBe(true))
    expect(result.current).toMatchObject({
      source: NEXT,
      agentInstance: undefined,
      hold: null,
      held: false,
      sessionHeld: false,
      menu: { conversationId: 5, value: NEXT, next: null, reason: null },
    })
    act(() => result.current.menu.onPick?.("claude_code"))
    expect(onPick).toHaveBeenCalledExactlyOnceWith("claude_code")
    expect(picks()).toEqual({})
  })

  it("can go there though it can't go on where it is", async () => {
    answers({ instance: "codex", gone: "removed", next: { instance: NEXT } })
    const { result } = await composer(GOES)
    await waitFor(() => expect(result.current.sessionHeld).toBe(true))
    expect(result.current).toMatchObject({ hold: null, held: false })
  })

  it("waits when it can't be used there any more", async () => {
    answers({ instance: "codex", next: { instance: NEXT } })
    await serve([OWN, { ...WORK, enabled: false }])
    const { result } = await composer(GOES)
    expect(result.current).toMatchObject({
      hold: "turned_off",
      held: true,
      sessionHeld: false,
      menu: { value: NEXT, gone: "turned_off" },
    })
  })

  it("isn't on the other agent's any more once that is taken back", async () => {
    answers({ instance: "codex", next: { instance: NEXT } })
    const { result } = await composer({ ...OPEN, agentType: "codex" })
    await waitFor(() => expect(result.current.source).toBe("codex"))
    expect(result.current).toMatchObject({ hold: null, menu: { next: null } })
  })
})

describe("a conversation", () => {
  it("is on the one its row names, or the agent's own settings", async () => {
    list(row({ agent_instance: "claude_code@work" }))
    const { result } = await composer(OPEN)
    expect(result.current.source).toBe("claude_code@work")
    expect(result.current.agentInstance).toBeUndefined()
    list(row())
    expect(result.current.source).toBe("claude_code")
  })

  it("goes by the row it loaded where the list doesn't have it", async () => {
    const { result } = await composer({
      ...OPEN,
      loadedRow: row({ agent_instance: "claude_code@work" }),
    })
    expect(result.current.source).toBe("claude_code@work")
  })

  it("isn't a guess until something says it", async () => {
    const { result } = await composer(OPEN)
    expect(result.current.source).toBeNull()
    expect(result.current.held).toBe(false)
  })

  it("follows its session, which knows of a switch before the row", async () => {
    list(row())
    const { result } = await composer(OPEN)
    says(5, { instance: "claude_code@work" })
    expect(result.current.source).toBe("claude_code@work")
  })

  it("keeps the draft's pick until its new row is read", async () => {
    setDraftSource("tab-1", "claude_code@work")
    setDraftSource("tab-2", "codex")
    const { result } = await composer({ ...OPEN, runtimeConversationId: -1 })
    expect(result.current.source).toBe("claude_code@work")
    expect(picks()).toHaveProperty("tab-1")
    list(row({ agent_instance: "claude_code@work" }))
    expect(result.current.source).toBe("claude_code@work")
    expect(picks()).toEqual({ "tab-2": "codex" })
  })

  it("takes the backend's word over all of them", async () => {
    answers({
      instance: "claude_code@work",
      reason: { type: "went_back", from: "claude_code" },
      stays: true,
    })
    list(row())
    says(5, { instance: "claude_code" })
    const { result } = await composer(OPEN)
    await waitFor(() => expect(result.current.source).toBe("claude_code@work"))
    expect(result.current.menu).toMatchObject({
      conversationId: 5,
      reason: { type: "went_back" },
      stays: true,
      locked: false,
    })
  })

  it("can't go on where it is, unless another is picked", async () => {
    answers({ gone: "turned_off" })
    list(row())
    const { result, unmount } = await composer(OPEN)
    await waitFor(() => expect(result.current.hold).toBe("turned_off"))
    expect(result.current.held).toBe(true)
    unmount()

    answers({ gone: "turned_off", next: { instance: "claude_code@work" } })
    const again = await composer(OPEN)
    await waitFor(() => expect(again.result.current.hold).toBeNull())
    expect(again.result.current.held).toBe(false)
    expect(again.result.current.menu).toMatchObject({
      value: "claude_code",
      gone: "turned_off",
      next: { instance: "claude_code@work" },
      nextGone: null,
    })
  })

  it("keeps a pick for the next message that can't be used any more, and waits", async () => {
    answers({ next: { instance: "claude_code@work" } })
    list(row())
    const { result } = await composer(OPEN)
    await waitFor(() => expect(result.current.menu.next).not.toBeNull())
    expect(result.current).toMatchObject({ hold: null, held: false })
    await serve([OWN, { ...WORK, enabled: false }])
    expect(result.current).toMatchObject({
      source: "claude_code",
      hold: "turned_off",
      held: true,
      menu: {
        next: { instance: "claude_code@work" },
        nextGone: "turned_off",
        gone: null,
      },
    })
    await serve([OWN])
    expect(result.current.hold).toBe("removed")
    await serve([OWN, WORK])
    expect(result.current).toMatchObject({ hold: null, held: false })
  })

  it("waits for another pick than one its folder doesn't use", async () => {
    useAppWorkspaceStore.setState({
      allFolders: [
        {
          id: 1,
          parent_id: null,
          source_limits: { claude_code: ["claude_code"] },
        },
      ] as unknown as FolderDetail[],
    })
    answers({ next: { instance: "claude_code@work" } })
    list(row())
    const { result } = await composer({ ...OPEN, folderId: 1 })
    await waitFor(() => expect(result.current.hold).toBe("not_in_this_folder"))
    // What can be switched to, the backend says for a conversation.
    expect(result.current.menu.limits).toBeNull()
    // What else may be put right for it, its folder does.
    expect(result.current.limits).toEqual(["claude_code"])
  })

  it("waits after a refused first message until the rules pick one", async () => {
    answers({})
    list(row())
    const next: PickOutcome = {
      type: "ask_user",
      candidates: ["claude_code@work"],
    }
    await serve([OWN, WORK], { next })
    const { result } = await composer(OPEN)
    expect(result.current).toMatchObject({ preview: null, held: false })
    act(() =>
      noteSourceRefusal(5, {
        code: "source_ask",
        candidates: ["claude_code@work"],
      })
    )
    expect(result.current).toMatchObject({
      source: "claude_code",
      agentInstance: undefined,
      preview: next,
      hold: null,
      held: true,
      refused: { code: "source_ask" },
    })
    // Settled in the settings, or on the phone.
    await serve([OWN, WORK])
    expect(result.current.held).toBe(false)
  })

  it("of a sub-agent leaves the choice to its parent", async () => {
    const { result } = await composer({
      ...OPEN,
      loadedRow: row({ kind: "delegate" }),
    })
    expect(result.current.menu.locked).toBe(true)
  })
})
