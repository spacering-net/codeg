import { beforeEach, describe, expect, it, vi } from "vitest"

const mocks = vi.hoisted(() => ({
  call: vi.fn(),
  subscribe: vi.fn(),
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call: mocks.call }),
}))

vi.mock("@/lib/platform", () => ({
  subscribe: mocks.subscribe,
}))

import {
  AGENT_SIGN_IN_FLOW_EVENT,
  cancelAgentSignIn,
  confirmAgentSignIn,
  getAgentSignIn,
  startAgentSignIn,
  submitAgentSignInCode,
  subscribeAgentSignIn,
} from "./agent-auth"

/** Let the subscription's promise settle. */
async function settle() {
  await Promise.resolve()
  await Promise.resolve()
}

describe("agent-auth api", () => {
  beforeEach(() => {
    mocks.call.mockReset()
    mocks.subscribe.mockReset()
  })

  it("starts a sign-in, the method left to the agent", async () => {
    mocks.call.mockResolvedValue({ instance: "codex@work", phase: "starting" })
    const flow = await startAgentSignIn("codex@work")
    expect(flow.phase).toBe("starting")
    expect(mocks.call).toHaveBeenCalledWith("agent_auth_start", {
      instance: "codex@work",
      interaction: null,
    })
  })

  it("asks for the terminal sign-in", async () => {
    mocks.call.mockResolvedValue({
      instance: "pi",
      phase: "waiting",
      interaction: { type: "terminal", command: "pi auth login" },
    })
    const interaction = { type: "terminal" as const, command: "" }
    const flow = await startAgentSignIn("pi", interaction)
    expect(flow.interaction).toEqual({
      type: "terminal",
      command: "pi auth login",
    })
    expect(mocks.call).toHaveBeenCalledWith("agent_auth_start", {
      instance: "pi",
      interaction,
    })
  })

  it("reads an unknown interaction as unknown", async () => {
    mocks.call.mockResolvedValue({
      instance: "claude_code",
      phase: "waiting",
      interaction: { type: "carrier_pigeon" },
    })
    const flow = await startAgentSignIn("claude_code")
    expect(flow.interaction).toEqual({ type: "unknown" })
  })

  it("fails on a flow it can't read", async () => {
    mocks.call.mockResolvedValue({ phase: "starting" })
    await expect(startAgentSignIn("codex")).rejects.toThrow()
  })

  it("hands over a pasted code", async () => {
    mocks.call.mockResolvedValue({
      instance: "claude_code",
      phase: "verifying",
    })
    const flow = await submitAgentSignInCode("claude_code", 7, "fixture-code")
    expect(flow.phase).toBe("verifying")
    expect(mocks.call).toHaveBeenCalledWith(
      "agent_auth_submit_code",
      { instance: "claude_code", flow: 7, code: "fixture-code" },
      { timeoutMs: 240_000 }
    )
  })

  it("says that a sign-in is done", async () => {
    mocks.call.mockResolvedValue({ instance: "gemini", phase: "succeeded" })
    const flow = await confirmAgentSignIn("gemini", 7)
    expect(flow.phase).toBe("succeeded")
    expect(mocks.call).toHaveBeenCalledWith("agent_auth_confirm", {
      instance: "gemini",
      flow: 7,
    })
  })

  it("reads how a sign-in stands, or that there is none", async () => {
    mocks.call.mockResolvedValueOnce({
      instance: "codex@work",
      phase: "succeeded",
    })
    const flow = await getAgentSignIn("codex@work")
    expect(flow?.phase).toBe("succeeded")
    mocks.call.mockResolvedValueOnce(null)
    await expect(getAgentSignIn("codex@work")).resolves.toBeNull()
    expect(mocks.call).toHaveBeenCalledWith("agent_auth_flow", {
      instance: "codex@work",
    })
  })

  it("cancels", async () => {
    mocks.call.mockResolvedValue(null)
    await expect(cancelAgentSignIn("codex@work", 7)).resolves.toBeUndefined()
    expect(mocks.call).toHaveBeenCalledWith("agent_auth_cancel", {
      instance: "codex@work",
      flow: 7,
    })
  })

  it("hands on the flows it can read, until unsubscribed", async () => {
    const listener: { send?: (payload: unknown) => void } = {}
    const off = vi.fn()
    mocks.subscribe.mockImplementation(
      async (event: string, cb: (payload: unknown) => void) => {
        expect(event).toBe(AGENT_SIGN_IN_FLOW_EVENT)
        listener.send = cb
        return off
      }
    )
    const seen: string[] = []
    const unsubscribe = subscribeAgentSignIn((flow) => {
      seen.push(`${flow.instance}:${flow.phase}`)
    })
    await settle()
    listener.send?.({ instance: "codex@work", phase: "waiting" })
    listener.send?.({ phase: "failed" })
    expect(seen).toEqual(["codex@work:waiting"])

    unsubscribe()
    expect(off).toHaveBeenCalledTimes(1)
    listener.send?.({ instance: "codex@work", phase: "succeeded" })
    expect(seen).toEqual(["codex@work:waiting"])
  })

  it("drops a subscription that resolves after unsubscribing", async () => {
    const off = vi.fn()
    mocks.subscribe.mockResolvedValue(off)
    const unsubscribe = subscribeAgentSignIn(() => {})
    unsubscribe()
    await settle()
    expect(off).toHaveBeenCalledTimes(1)
  })
})
