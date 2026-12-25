import { describe, expect, it } from "vitest"

import type { SignInFlow, SignInInteraction } from "@/lib/agent-contract"

import {
  acceptFlow,
  isFinished,
  otherMethod,
  signInTerminalId,
  type TerminalInteraction,
} from "./sign-in-flow"

const flow = (
  phase: SignInFlow["phase"],
  interaction?: SignInInteraction
): SignInFlow => ({ instance: "codex", phase, interaction })

const BROWSER: SignInInteraction = {
  type: "browser",
  url: "https://auth.example.test/authorize",
}
const PASTE: SignInInteraction = {
  type: "paste_code",
  url: "https://auth.example.test/authorize",
}
const DEVICE: SignInInteraction = {
  type: "device_code",
  url: "https://auth.example.test/device",
  user_code: "ABCD-1234",
}
const TERMINAL: SignInInteraction = { type: "terminal", command: "x" }

describe("isFinished", () => {
  it("is true only once the backend is done", () => {
    expect(isFinished("starting")).toBe(false)
    expect(isFinished("waiting")).toBe(false)
    expect(isFinished("verifying")).toBe(false)
    expect(isFinished("succeeded")).toBe(true)
    expect(isFinished("failed")).toBe(true)
    expect(isFinished("cancelled")).toBe(true)
  })
})

describe("acceptFlow", () => {
  it("takes anything when nothing has been said yet", () => {
    expect(acceptFlow(null, flow("waiting", BROWSER), "response")).toBe(true)
    expect(acceptFlow(null, flow("starting"), "event")).toBe(true)
  })

  it("lets an event switch the method mid-way", () => {
    expect(
      acceptFlow(flow("waiting", BROWSER), flow("waiting", PASTE), "event")
    ).toBe(true)
  })

  it("never moves the flow back a phase on a late answer", () => {
    expect(
      acceptFlow(flow("verifying", PASTE), flow("waiting", PASTE), "response")
    ).toBe(false)
    expect(
      acceptFlow(flow("waiting", BROWSER), flow("starting"), "response")
    ).toBe(false)
  })

  it("lands an answer in the same phase or later", () => {
    const retry = { ...flow("waiting", PASTE), error: "That code didn't work" }
    expect(acceptFlow(flow("waiting", PASTE), retry, "response")).toBe(true)
    expect(
      acceptFlow(flow("waiting", PASTE), flow("verifying", PASTE), "response")
    ).toBe(true)
  })

  it("keeps a finished flow finished", () => {
    for (const done of ["succeeded", "failed", "cancelled"] as const) {
      expect(acceptFlow(flow(done), flow("waiting", BROWSER), "event")).toBe(
        false
      )
      expect(acceptFlow(flow(done), flow("verifying"), "response")).toBe(false)
    }
  })
})

describe("otherMethod", () => {
  it("is the terminal for every method but the terminal itself", () => {
    expect(otherMethod("claude_code", BROWSER)).toBe("terminal")
    expect(otherMethod("claude_code", PASTE)).toBe("terminal")
    expect(otherMethod("open_code", DEVICE)).toBe("terminal")
    expect(otherMethod("pi", TERMINAL)).toBeNull()
    expect(otherMethod("pi", { type: "unknown" })).toBeNull()
    expect(otherMethod("pi", undefined)).toBeNull()
  })

  it("is a code beside Codex's browser, and never a terminal", () => {
    expect(otherMethod("codex", BROWSER)).toBe("code")
    for (const shown of [DEVICE, PASTE, TERMINAL, undefined]) {
      expect(otherMethod("codex", shown)).toBeNull()
    }
  })
})

describe("signInTerminalId", () => {
  it("keys the backend's PTY off the instance", () => {
    expect(
      signInTerminalId("pi@work", {
        type: "terminal",
        command: "pi auth login anthropic",
      })
    ).toBe("agent-sign-in-pi@work")
  })

  it("uses the PTY id the flow names, when it names one", () => {
    const interaction = {
      type: "terminal",
      command: "pi auth login anthropic",
      terminal_id: "pty-7",
    } as TerminalInteraction
    expect(signInTerminalId("pi", interaction)).toBe("pty-7")
  })
})
