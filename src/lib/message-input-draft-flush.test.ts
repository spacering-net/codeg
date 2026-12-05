import type { JSONContent } from "@tiptap/core"
import { afterEach, beforeEach, describe, expect, it } from "vitest"

import {
  flushMessageInputDrafts,
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "./message-input-draft"

const DOC: JSONContent = {
  type: "doc",
  content: [{ type: "paragraph", content: [{ type: "text", text: "hello" }] }],
}

const V2 = (k: string) => `codeg:message-input-draft:v2:${k}`

/** jsdom has no requestIdleCallback, so the module would flush synchronously.
 *  Stub it to keep the write pending until the test fires the callback — the
 *  same deferral a real browser applies. */
function deferIdleWrites() {
  const win = window as unknown as { requestIdleCallback?: unknown }
  const hadIdle = "requestIdleCallback" in win
  let pending: (() => void) | null = null
  win.requestIdleCallback = (cb: () => void) => {
    pending = cb
    return 1
  }
  return {
    hasPending: () => pending != null,
    restore: () => {
      if (!hadIdle) delete win.requestIdleCallback
    },
  }
}

beforeEach(() => {
  localStorage.clear()
})

afterEach(() => {
  const win = window as unknown as { requestIdleCallback?: unknown }
  delete win.requestIdleCallback
})

describe("flushMessageInputDrafts", () => {
  it("writes a draft that is still waiting for its idle callback", () => {
    const idle = deferIdleWrites()
    try {
      saveMessageInputDraftV2("k-unmount", DOC)
      // Nothing on disk yet: the write is queued for the next idle slot.
      expect(localStorage.getItem(V2("k-unmount"))).toBeNull()

      flushMessageInputDrafts()

      expect(localStorage.getItem(V2("k-unmount"))).not.toBeNull()
      expect(loadMessageInputDraftV2("k-unmount")).toEqual({
        kind: "doc",
        doc: DOC,
      })
    } finally {
      idle.restore()
    }
  })

  it("is a no-op when nothing is queued", () => {
    const idle = deferIdleWrites()
    try {
      expect(() => flushMessageInputDrafts()).not.toThrow()
      expect(idle.hasPending()).toBe(false)
    } finally {
      idle.restore()
    }
  })
})
