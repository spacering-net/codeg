import { beforeEach, describe, expect, it } from "vitest"

import { getSavedPrefsForConnect } from "@/lib/selector-prefs-storage"
import {
  mountedAskRuntimeId,
  selectedAsk,
  useAskConversationStore,
} from "./ask-conversation-store"
import {
  resetDraftSourcesForTest,
  useDraftSourcesStore,
} from "./draft-sources-store"

const draft = {
  blocks: [{ type: "text" as const, text: "why?" }],
  displayText: "why?",
}

function openNew() {
  return useAskConversationStore.getState().openNew({
    parentConversationId: 1,
    agentType: "claude_code",
    agentInstance: null,
    folderId: 3,
    workingDir: "/repo",
    initialSend: { draft, modeId: null },
  })
}

function openExisting(conversationId: number) {
  return useAskConversationStore.getState().openExisting({
    kind: "ask",
    parentConversationId: 1,
    conversationId,
    agentType: "claude_code",
    folderId: 3,
    workingDir: "/repo",
  })
}

beforeEach(() => {
  useAskConversationStore.getState().reset()
  resetDraftSourcesForTest()
})

describe("docked ask conversations", () => {
  it("keeps each source's draft when another parent asks, without sharing discard consent", () => {
    openNew()
    const first = selectedAsk(useAskConversationStore.getState(), 1)
    expect(openExisting(9)).toBe(false)
    expect(
      useAskConversationStore.getState().openNew({
        parentConversationId: 2,
        agentType: "codex",
        folderId: 4,
        workingDir: "/other",
        initialSend: { draft, modeId: null },
      })
    ).toBe(true)
    expect(selectedAsk(useAskConversationStore.getState(), 1)).toBe(first)
    expect(selectedAsk(useAskConversationStore.getState(), 2)?.folderId).toBe(4)
    expect(openExisting(9)).toBe(false)
  })

  it("refuses replacing an unsent ask once, for a new ask or an existing one", () => {
    openNew()
    expect(openExisting(9)).toBe(false)
    expect(openNew()).toBe(true)
    expect(
      selectedAsk(useAskConversationStore.getState(), 1)?.initialSend
    ).not.toBeNull()
    expect(openExisting(9)).toBe(false)
    expect(openExisting(9)).toBe(true)
    expect(
      selectedAsk(useAskConversationStore.getState(), 1)?.conversationId
    ).toBe(9)
  })

  it("keeps the source and root selection when the server normalizes a parent", () => {
    openNew()
    const store = useAskConversationStore.getState()
    const { contextKey } = selectedAsk(store, 1)!
    store.setCreating(contextKey, true)
    store.consumeInitialSend(contextKey)
    store.setCreated(contextKey, 12, 3, -111)
    expect(mountedAskRuntimeId(12)).toBe(-111)
    expect(mountedAskRuntimeId(null)).toBeNull()
    const updated = useAskConversationStore.getState()
    expect(updated.reveal).toBe(store.reveal)
    expect(selectedAsk(updated, 1)).toEqual(selectedAsk(updated, 3))
    expect(selectedAsk(updated, 1)).toMatchObject({
      conversationId: 12,
      parentConversationId: 3,
      creating: true,
      initialSend: null,
    })
    store.removeConversation(12)
    expect(mountedAskRuntimeId(12)).toBeNull()
    expect(useAskConversationStore.getState().selected).toEqual({})
    expect(useAskConversationStore.getState().targets).toEqual({})
  })

  it("keeps an admitted first send until idle even after opening another question", () => {
    openNew()
    const store = useAskConversationStore.getState()
    const { contextKey } = selectedAsk(store, 1)!
    store.setCreating(contextKey, true)
    store.consumeInitialSend(contextKey)
    expect(openExisting(9)).toBe(true)
    store.setCreated(contextKey, 12, 1, -111)
    store.prune(contextKey)
    expect(useAskConversationStore.getState().targets[contextKey]).toBeDefined()
    expect(
      selectedAsk(useAskConversationStore.getState(), 1)?.conversationId
    ).toBe(9)
    store.setCreating(contextKey, false)
    store.prune(contextKey)
    expect(
      useAskConversationStore.getState().targets[contextKey]
    ).toBeUndefined()
  })

  it("keeps the surface when the ask on show is opened again", () => {
    openExisting(5)
    expect(mountedAskRuntimeId(5)).toBe(5)
    const before = selectedAsk(useAskConversationStore.getState(), 1)
    expect(openExisting(5)).toBe(true)
    expect(selectedAsk(useAskConversationStore.getState(), 1)).toBe(before)
    expect(before?.contextKey).toBe("ask-drawer-5")
  })

  it("starts a new ask's connection from the composer's config picks", () => {
    const store = useAskConversationStore.getState()
    expect(
      store.openNew({
        parentConversationId: 1,
        agentType: "codex",
        folderId: 3,
        workingDir: "/repo",
        initialSend: { draft, modeId: null },
        configValues: { model: "gpt-6.2" },
      })
    ).toBe(true)
    const key = selectedAsk(useAskConversationStore.getState(), 1)!.contextKey
    expect(getSavedPrefsForConnect("codex", key).configValues).toEqual({
      model: "gpt-6.2",
    })

    // Sent, then replaced: the selection goes with the surface.
    useAskConversationStore.getState().consumeInitialSend(key)
    expect(openExisting(5)).toBe(true)
    store.prune(key)
    expect(getSavedPrefsForConnect("codex", key).configValues).toBeNull()
  })

  it("keeps a source pick with its draft until replacement is confirmed", () => {
    const ask = useAskConversationStore.getState()
    expect(
      ask.openNew({
        parentConversationId: 1,
        agentType: "codex",
        agentInstance: "codex@work",
        folderId: 3,
        workingDir: "/repo",
        initialSend: { draft, modeId: null },
      })
    ).toBe(true)
    const target = selectedAsk(useAskConversationStore.getState(), 1)!
    expect(target).not.toHaveProperty("agentInstance")
    expect(openExisting(5)).toBe(false)
    expect(useDraftSourcesStore.getState().picks).toEqual({
      [target.contextKey]: "codex@work",
    })
    expect(openExisting(5)).toBe(true)
    expect(useDraftSourcesStore.getState().picks).toEqual({})
  })

  it("keeps a question with no conversation yet when its source tab closes", () => {
    openNew()
    const store = useAskConversationStore.getState()
    const { contextKey } = selectedAsk(store, 1)!
    // The agent never came up: the text is back in the panel's composer.
    store.consumeInitialSend(contextKey)
    store.retainSources(new Set())
    store.prune(contextKey)
    const kept = selectedAsk(useAskConversationStore.getState(), 1)
    expect(kept?.contextKey).toBe(contextKey)

    store.setCreated(contextKey, 12, 1, -111)
    store.retainSources(new Set())
    expect(selectedAsk(useAskConversationStore.getState(), 1)).toBeNull()
  })

  it("brings back the ask selected for a source, only where there is one", () => {
    const store = useAskConversationStore.getState()
    store.showSelected(1)
    expect(useAskConversationStore.getState().reveal).toBeNull()
    openNew()
    const before = useAskConversationStore.getState()
    store.showSelected(1)
    const after = useAskConversationStore.getState()
    expect(after.reveal).toEqual({ parentId: 1 })
    expect(after.reveal).not.toBe(before.reveal)
    expect(selectedAsk(after, 1)).toBe(selectedAsk(before, 1))
  })

  it("registers nothing when the new ask is refused", () => {
    openNew()
    const refused = useAskConversationStore.getState().openNew({
      parentConversationId: 1,
      agentType: "codex",
      folderId: 3,
      workingDir: "/repo",
      initialSend: { draft, modeId: null },
      configValues: { model: "gpt-6.2" },
    })
    expect(refused).toBe(false)
    // The unsent ask on show keeps its place.
    expect(selectedAsk(useAskConversationStore.getState(), 1)?.agentType).toBe(
      "claude_code"
    )
  })
})
