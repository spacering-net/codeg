import { describe, expect, it, vi } from "vitest"

import {
  canSendPageToAssistant,
  registerAssistantPageHandoff,
  sendPageToAssistant,
  subscribeAssistantPageHandoff,
} from "./assistant-page-handoff"

describe("assistant page handoff", () => {
  it("has no destination until a composer registers", () => {
    expect(canSendPageToAssistant()).toBe(false)
    expect(sendPageToAssistant({ label: "", text: "x", uri: "u" })).toBe(false)
  })

  it("delivers synchronously to the mounted box and unregisters cleanly", () => {
    const accept = vi.fn()
    const unregister = registerAssistantPageHandoff(accept)

    expect(canSendPageToAssistant()).toBe(true)
    expect(
      sendPageToAssistant({ label: "Button", text: "button#save", uri: "u" })
    ).toBe(true)
    expect(accept).toHaveBeenCalledWith({
      label: "Button",
      text: "button#save",
      uri: "u",
    })

    unregister()
    expect(canSendPageToAssistant()).toBe(false)
  })

  it("notifies subscribers when the destination comes and goes", () => {
    const listener = vi.fn()
    const unsubscribe = subscribeAssistantPageHandoff(listener)
    const unregister = registerAssistantPageHandoff(() => {})

    expect(listener).toHaveBeenCalledTimes(1)
    unregister()
    expect(listener).toHaveBeenCalledTimes(2)

    unsubscribe()
    unregister()
    expect(listener).toHaveBeenCalledTimes(2)
  })
})
