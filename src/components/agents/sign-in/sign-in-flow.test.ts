import { describe, expect, it } from "vitest"

import type { SignInFlow, SignInInteraction } from "@/lib/agent-contract"

import {
  acceptFlow,
  isFinished,
  otherMethods,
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

  it("goes by the later sign-in, whatever became of the earlier one", () => {
    const of = (id: number, phase: SignInFlow["phase"]) => ({
      ...flow(phase),
      id,
    })
    const [first, second] = [of(1, "succeeded"), of(2, "starting")]
    expect(acceptFlow(first, second, "event")).toBe(true)
    expect(acceptFlow(second, of(1, "cancelled"), "event")).toBe(false)
  })
})

describe("otherMethods", () => {
  it("offers a code and the terminal for whom the shown way fails", () => {
    expect(otherMethods("claude_code", BROWSER)).toEqual(["code", "terminal"])
    expect(otherMethods("claude_code", PASTE)).toEqual(["terminal"])
    expect(otherMethods("open_code", DEVICE)).toEqual(["terminal"])
    expect(otherMethods("pi", TERMINAL)).toEqual([])
    expect(otherMethods("pi", { type: "unknown" })).toEqual([])
    expect(otherMethods("pi", undefined)).toEqual([])
  })

  it("never offers Codex a terminal", () => {
    expect(otherMethods("codex", BROWSER)).toEqual(["code"])
    for (const shown of [DEVICE, PASTE]) {
      expect(otherMethods("codex", shown)).toEqual([])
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
    ).toBe("agent-sign-in-pi:work")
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
