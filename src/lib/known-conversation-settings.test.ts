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
    rememberConversationSettings(5, { mode: "plan" })
    rememberConversationSettings(6, { options: { model: "opus" } })
    rememberConversationSettings(5, { mode: "auto" })
    expect(getKnownConversationSettings(5)).toEqual({ mode: "auto" })
    expect(getKnownConversationSettings(6)).toEqual({
      options: { model: "opus" },
    })
    expect(getKnownConversationSettings(7)).toBeUndefined()
  })

  it("isn't another backend's", () => {
    rememberConversationSettings(5, { mode: "plan" })
    backend.key = "remote-a"
    expect(getKnownConversationSettings(5)).toBeUndefined()
  })

  it("is kept for the ones opened last", () => {
    for (let id = 0; id <= MAX_CONVERSATIONS; id += 1) {
      rememberConversationSettings(id, { mode: "plan" })
    }
    expect(getKnownConversationSettings(0)).toBeUndefined()
    expect(getKnownConversationSettings(1)).toEqual({ mode: "plan" })
  })

  it("is nothing where what is stored can't be read", () => {
    for (const stored of ["{", "{}", '[[5,{"mode":1}],[5,null],5]']) {
      localStorage.setItem(KEY, stored)
      expect(getKnownConversationSettings(5)).toBeUndefined()
    }
    rememberConversationSettings(5, { mode: "plan" })
    expect(getKnownConversationSettings(5)).toEqual({ mode: "plan" })
  })
})
