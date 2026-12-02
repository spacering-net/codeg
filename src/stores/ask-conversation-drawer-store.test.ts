import { beforeEach, describe, expect, it } from "vitest"

import {
  getSavedPrefsForConnect,
  setConnectSelection,
} from "@/lib/selector-prefs-storage"
import { resetBackendScopedStores } from "@/stores/backend-scoped-store-reset"
import { useAskConversationDrawerStore } from "./ask-conversation-drawer-store"

const draft = {
  blocks: [{ type: "text" as const, text: "why?" }],
  displayText: "why?",
}

function openNew() {
  return useAskConversationDrawerStore.getState().openNew({
    parentConversationId: 1,
    agentType: "claude_code",
    folderId: 3,
    workingDir: "/repo",
    initialSend: { draft, modeId: null },
  })
}

function openExisting(conversationId: number) {
  return useAskConversationDrawerStore.getState().openExisting({
    kind: "ask",
    parentConversationId: 1,
    conversationId,
    agentType: "claude_code",
    folderId: 3,
    workingDir: "/repo",
  })
}

beforeEach(() => {
  useAskConversationDrawerStore.setState({
    target: null,
    activeByParent: {},
    targets: {},
    parentId: null,
    revealRequest: 0,
    collapseRequest: 0,
    creatingKeys: {},
    discardArmed: false,
    creatingKey: null,
  })
})

describe("ask conversation drawer store", () => {
  it("collapses an unsent ask without discarding or arming replacement", () => {
    openNew()
    const target = useAskConversationDrawerStore.getState().target
    expect(useAskConversationDrawerStore.getState().close()).toBe(true)
    expect(useAskConversationDrawerStore.getState().target).toBe(target)
    expect(useAskConversationDrawerStore.getState().discardArmed).toBe(false)
    expect(openExisting(9)).toBe(false)
  })

  it("follows each parent and applies background creation to its own target", () => {
    openNew()
    const key = useAskConversationDrawerStore.getState().target!.contextKey
    useAskConversationDrawerStore.getState().followParent(2)
    expect(useAskConversationDrawerStore.getState().target).toBeNull()
    useAskConversationDrawerStore.getState().setCreated(key, 12, 1)
    useAskConversationDrawerStore.getState().followParent(1)
    expect(
      useAskConversationDrawerStore.getState().target?.conversationId
    ).toBe(12)
  })

  it("refuses replacing an unsent ask once, for a new ask or an existing one", () => {
    openNew()
    expect(openExisting(9)).toBe(false)
    expect(openNew()).toBe(true)
    expect(
      useAskConversationDrawerStore.getState().target?.initialSend
    ).not.toBeNull()
    expect(openExisting(9)).toBe(false)
    expect(openExisting(9)).toBe(true)
    expect(
      useAskConversationDrawerStore.getState().target?.conversationId
    ).toBe(9)
  })

  it("closes freely once the first message has been handed over", () => {
    openNew()
    const { contextKey } = useAskConversationDrawerStore.getState().target!
    useAskConversationDrawerStore.getState().consumeInitialSend(contextKey)
    // Filed under another conversation than the one it was asked from (an
    // ask asked from an ask): the drawer follows it there.
    useAskConversationDrawerStore.getState().setCreated(contextKey, 12, 3)
    expect(useAskConversationDrawerStore.getState().target).toMatchObject({
      conversationId: 12,
      parentConversationId: 3,
    })
    expect(useAskConversationDrawerStore.getState().close()).toBe(true)
  })

  it("collapses while the first send is creating the row", () => {
    openNew()
    const { contextKey } = useAskConversationDrawerStore.getState().target!
    useAskConversationDrawerStore.getState().setCreating(contextKey, true)
    useAskConversationDrawerStore.getState().consumeInitialSend(contextKey)
    expect(useAskConversationDrawerStore.getState().close()).toBe(true)

    useAskConversationDrawerStore.getState().setCreating(contextKey, false)
    expect(useAskConversationDrawerStore.getState().close()).toBe(true)
  })

  it("keeps the surface when the ask on show is opened again", () => {
    openExisting(5)
    const before = useAskConversationDrawerStore.getState().target
    expect(openExisting(5)).toBe(true)
    expect(useAskConversationDrawerStore.getState().target).toBe(before)
    expect(before?.contextKey).toBe("ask-drawer-5")
  })

  it("starts a new ask's connection from the composer's config picks", () => {
    const store = useAskConversationDrawerStore.getState()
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
    const key = useAskConversationDrawerStore.getState().target!.contextKey
    expect(getSavedPrefsForConnect("codex", key).configValues).toEqual({
      model: "gpt-6.2",
    })

    // Sent, then closed: the selection goes with the surface.
    useAskConversationDrawerStore.getState().consumeInitialSend(key)
    expect(useAskConversationDrawerStore.getState().close()).toBe(true)
    expect(getSavedPrefsForConnect("codex", key).configValues).toEqual({
      model: "gpt-6.2",
    })
  })

  it("registers nothing when the new ask is refused", () => {
    openNew()
    const refused = useAskConversationDrawerStore.getState().openNew({
      parentConversationId: 1,
      agentType: "codex",
      folderId: 3,
      workingDir: "/repo",
      initialSend: { draft, modeId: null },
      configValues: { model: "gpt-6.2" },
    })
    expect(refused).toBe(false)
    // The unsent ask on show keeps its place.
    expect(useAskConversationDrawerStore.getState().target?.agentType).toBe(
      "claude_code"
    )
  })
})

it("removes a deliberately replaced queued send so it cannot send invisibly later", () => {
  openNew()
  const discardedKey =
    useAskConversationDrawerStore.getState().target!.contextKey
  expect(openExisting(9)).toBe(false)
  expect(openExisting(9)).toBe(true)
  expect(
    useAskConversationDrawerStore.getState().targets[discardedKey]
  ).toBeUndefined()
})

it("keeps a question selected in its source tab when the backend normalizes its parent", () => {
  openNew()
  const key = useAskConversationDrawerStore.getState().target!.contextKey
  useAskConversationDrawerStore.getState().setCreated(key, 12, 3)
  useAskConversationDrawerStore.getState().followParent(1)
  expect(useAskConversationDrawerStore.getState().target?.conversationId).toBe(
    12
  )
  expect(
    useAskConversationDrawerStore.getState().activeByParent[3]?.contextKey
  ).toBe(key)
})

it("allows replacing a creating surface once initialSend is consumed and prunes unremembered idle targets", () => {
  openNew()
  const firstKey = useAskConversationDrawerStore.getState().target!.contextKey
  setConnectSelection(firstKey, "claude_code", { model: "sonnet" })
  useAskConversationDrawerStore.getState().setCreating(firstKey, true)
  useAskConversationDrawerStore.getState().consumeInitialSend(firstKey)
  expect(openExisting(9)).toBe(true)
  // Still creating in background: pruneTarget leaves it alone.
  useAskConversationDrawerStore.getState().pruneTarget(firstKey)
  expect(
    useAskConversationDrawerStore.getState().targets[firstKey]
  ).toBeDefined()
  useAskConversationDrawerStore.getState().setCreating(firstKey, false)
  expect(
    useAskConversationDrawerStore.getState().creatingKeys[firstKey]
  ).toBeUndefined()
  useAskConversationDrawerStore.getState().pruneTarget(firstKey)
  expect(
    useAskConversationDrawerStore.getState().targets[firstKey]
  ).toBeUndefined()
  expect(
    getSavedPrefsForConnect("claude_code", firstKey).configValues
  ).toBeNull()
})

it("preserves root parent on sibling switch from a normalized child tab and resets on backend switch", () => {
  expect(
    useAskConversationDrawerStore.getState().openExisting({
      kind: "ask",
      parentConversationId: 1,
      sourceParentId: 10,
      conversationId: 11,
      agentType: "claude_code",
      folderId: 3,
      workingDir: "/repo",
    })
  ).toBe(true)
  const state = useAskConversationDrawerStore.getState()
  expect(state.parentId).toBe(10)
  expect(state.target?.parentConversationId).toBe(1)
  expect(state.activeByParent[10]?.conversationId).toBe(11)
  expect(state.activeByParent[1]?.conversationId).toBe(11)

  resetBackendScopedStores()
  expect(useAskConversationDrawerStore.getState().targets).toEqual({})
  expect(useAskConversationDrawerStore.getState().activeByParent).toEqual({})
  expect(useAskConversationDrawerStore.getState().target).toBeNull()
})
