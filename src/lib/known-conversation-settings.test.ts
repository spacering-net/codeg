import { beforeEach, describe, expect, it, vi } from "vitest"

const backend = vi.hoisted(() => ({ key: "local" }))
vi.mock("@/lib/backend-storage-key", () => ({
  backendStorageKey: () => backend.key,
}))

import {
  getKnownConversationSettings,
  MAX_CONVERSATIONS,
  rememberConversationSettings,
} from "@/lib/known-conversation-settings"

const KEY = "codeg:conversation-settings:local"

beforeEach(() => {
  localStorage.clear()
  backend.key = "local"
})

describe("what conversations were last set to", () => {
  it("is each one's own, and its latest", () => {
    rememberConversationSettings(5, "codex", { mode: "plan" })
    rememberConversationSettings(6, "codex", { options: { model: "gpt-6" } })
    rememberConversationSettings(5, "codex", { mode: "auto" })
    expect(getKnownConversationSettings(5, "codex")).toEqual({ mode: "auto" })
    expect(getKnownConversationSettings(6, "codex")).toEqual({
      options: { model: "gpt-6" },
    })
    expect(getKnownConversationSettings(7, "codex")).toBeUndefined()
  })

  it("is each agent's own in one that went from one to another", () => {
    rememberConversationSettings(5, "codex", { options: { model: "gpt-6" } })
    expect(getKnownConversationSettings(5, "claude_code")).toBeUndefined()
    rememberConversationSettings(5, "claude_code", { mode: "plan" })
    expect(getKnownConversationSettings(5, "codex")).toEqual({
      options: { model: "gpt-6" },
    })
    expect(getKnownConversationSettings(5, "claude_code")).toEqual({
      mode: "plan",
    })
  })

  it("isn't another backend's", () => {
    rememberConversationSettings(5, "codex", { mode: "plan" })
    backend.key = "remote-a"
    expect(getKnownConversationSettings(5, "codex")).toBeUndefined()
  })

  it("is kept for the ones opened last", () => {
    for (let id = 0; id <= MAX_CONVERSATIONS; id += 1) {
      rememberConversationSettings(id, "codex", { mode: "plan" })
    }
    expect(getKnownConversationSettings(0, "codex")).toBeUndefined()
    expect(getKnownConversationSettings(1, "codex")).toEqual({ mode: "plan" })
  })

  it("is nothing where what is stored can't be read", () => {
    const odd = '[[5,"codex",{"mode":1}],[5,"codex",null],[5,{}],5]'
    for (const stored of ["{", "{}", odd]) {
      localStorage.setItem(KEY, stored)
      expect(getKnownConversationSettings(5, "codex")).toBeUndefined()
    }
    rememberConversationSettings(5, "codex", { mode: "plan" })
    expect(getKnownConversationSettings(5, "codex")).toEqual({ mode: "plan" })
  })
})
