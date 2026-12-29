import { beforeEach, describe, expect, it, vi } from "vitest"

const remote = vi.hoisted(() => ({ id: null as number | null }))
vi.mock("@/lib/transport", () => ({
  getActiveRemoteConnectionId: () => remote.id,
}))

import {
  putOffAgentUpdatesStorageKey,
  readAnnouncedAgentUpdates,
  readPutOffAgentUpdates,
  writeAnnouncedAgentUpdates,
  writePutOffAgentUpdates,
} from "./update-check-storage"

beforeEach(() => {
  localStorage.clear()
  remote.id = null
})

describe("the agents' versions", () => {
  it("are kept apart for each backend", () => {
    writePutOffAgentUpdates({ gemini: "2.0.0" })
    writeAnnouncedAgentUpdates({ gemini: "2.0.0", grok: "1.1.0" })
    const local = putOffAgentUpdatesStorageKey()

    remote.id = 7
    expect(putOffAgentUpdatesStorageKey()).not.toBe(local)
    expect(readPutOffAgentUpdates()).toEqual({})
    expect(readAnnouncedAgentUpdates()).toEqual({})
    writePutOffAgentUpdates({ codex: "3.0.0" })

    remote.id = null
    expect(readPutOffAgentUpdates()).toEqual({ gemini: "2.0.0" })
    expect(readAnnouncedAgentUpdates()).toEqual({
      gemini: "2.0.0",
      grok: "1.1.0",
    })
  })

  it.each(["not json", "null", '"2.0.0"', '{"gemini":2}'])(
    "are none where the storage holds %s",
    (raw) => {
      localStorage.setItem(putOffAgentUpdatesStorageKey(), raw)
      expect(readPutOffAgentUpdates()).toEqual({})
    }
  )
})
