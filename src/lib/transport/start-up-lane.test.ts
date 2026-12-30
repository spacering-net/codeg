import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  closeStartUpLaneForTests,
  isBackgroundCall,
  openStartUpLane,
  startUpHold,
  startUpSettled,
} from "./start-up-lane"

const LIST = [
  "list_all_conversations",
  "list_open_folder_details",
  "list_all_folder_details",
  "list_folder_groups",
  "get_inbox_summary",
]

beforeEach(() => vi.useFakeTimers())
afterEach(() => {
  closeStartUpLaneForTests()
  vi.useRealTimers()
})

describe("the start-up lane", () => {
  it("holds nothing unless a page just opened", () => {
    expect(startUpHold("harness_status")).toBeNull()
  })

  it("lets the list go first, and never holds what it does not know", async () => {
    openStartUpLane()
    for (const command of [...LIST, "acp_connect"]) {
      expect(startUpHold(command)).toBeNull()
    }
    const over = vi.fn()
    void startUpHold("harness_status")!.then(over)
    for (const command of LIST.slice(1)) startUpSettled(command)
    await vi.advanceTimersByTimeAsync(0)
    expect(over).not.toHaveBeenCalled()
    startUpSettled(LIST[0])
    await vi.advanceTimersByTimeAsync(0)
    expect(over).toHaveBeenCalled()
    expect(startUpHold("harness_status")).toBeNull()
  })

  it("holds the background no longer than a moment", async () => {
    openStartUpLane()
    const over = vi.fn()
    void startUpHold("harness_status")!.then(over)
    await vi.advanceTimersByTimeAsync(3_000)
    expect(over).toHaveBeenCalled()
  })

  it("says which calls nothing on screen waits for", () => {
    for (const command of ["personal_agent_presence", "voice_get_status"]) {
      expect(isBackgroundCall(command)).toBe(true)
    }
    for (const command of [...LIST, "acp_open_connection"]) {
      expect(isBackgroundCall(command)).toBe(false)
    }
  })
})
