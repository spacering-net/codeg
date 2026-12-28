import { beforeEach, describe, expect, it, vi } from "vitest"
import {
  acpConnect,
  acpFindConnectionForConversation,
  acpFollowConversation,
} from "./api"

const { call, isDesktop } = vi.hoisted(() => ({
  call: vi.fn(),
  isDesktop: vi.fn(() => false),
}))
vi.mock("@/lib/transport", () => ({
  getTransport: () => ({ call }),
  getActiveRemoteConnectionId: () => null,
  isDesktop,
}))

const OPENED = { connectionId: "c-1", started: true }

/** The calls made of one command: what was sent, and how. */
const callsOf = (command: string) =>
  call.mock.calls.filter(([name]) => name === command)

const connect = (signal: AbortSignal, requestId = "r-1") =>
  acpConnect("codex", "/repo", "s-1", null, null, 7, null, {
    requestId,
    signal,
  })

describe("asking for a connection", () => {
  beforeEach(() => {
    call.mockReset().mockResolvedValue(OPENED)
    isDesktop.mockReturnValue(false)
  })

  it("names the connect, so that it can be asked for again", async () => {
    const { signal } = new AbortController()

    await expect(connect(signal)).resolves.toEqual(OPENED)

    expect(call).toHaveBeenCalledExactlyOnceWith(
      "acp_open_connection",
      expect.objectContaining({ requestId: "r-1", conversationId: 7 }),
      expect.objectContaining({ untilAnswered: true, signal })
    )
  })

  it("names each connect of its own when the caller does not", async () => {
    await acpConnect("codex")
    await acpConnect("codex")

    const [first, second] = callsOf("acp_open_connection").map(
      ([, args]) => args.requestId
    )
    expect(first).toBeTruthy()
    expect(second).not.toBe(first)
  })

  it("waits for an agent that takes long to start", async () => {
    call
      .mockResolvedValueOnce({ starting: true })
      .mockResolvedValueOnce({ starting: true })

    await expect(connect(new AbortController().signal)).resolves.toEqual(OPENED)

    const asked = callsOf("acp_open_connection").map(
      ([, args]) => args.requestId
    )
    expect(asked).toEqual(["r-1", "r-1", "r-1"])
  })

  it("tells the server when the connection is no longer wanted", async () => {
    const stop = new AbortController()
    call.mockImplementation(async (command: string) => {
      if (command !== "acp_open_connection") return true
      stop.abort()
      throw stop.signal.reason
    })

    await expect(connect(stop.signal)).rejects.toBe(stop.signal.reason)

    expect(callsOf("acp_abandon_connect")).toEqual([
      [
        "acp_abandon_connect",
        { requestId: "r-1" },
        expect.objectContaining({ untilAnswered: true }),
      ],
    ])
  })

  it("says when the connection was open already", async () => {
    call.mockResolvedValue({ connectionId: "c-1", started: false })
    const opened = await connect(new AbortController().signal)
    expect(opened.started).toBe(false)
  })

  it("asks an older server only once, as it can't tell a repeated connect", async () => {
    call.mockImplementation(async (command: string) => {
      if (command === "acp_connect") return "c-1"
      throw { code: "not_implemented", message: "Not found" }
    })

    await expect(connect(new AbortController().signal)).resolves.toEqual(OPENED)

    // Without `untilAnswered`, which would ask again.
    expect(call).toHaveBeenLastCalledWith(
      "acp_connect",
      expect.not.objectContaining({ requestId: "r-1" })
    )
  })

  it("asks the desktop's own backend, which always answers, directly", async () => {
    isDesktop.mockReturnValue(true)
    call.mockResolvedValue("c-1")
    await expect(connect(new AbortController().signal)).resolves.toEqual(OPENED)
    expect(call.mock.calls.map(([command]) => command)).toEqual(["acp_connect"])
  })

  it("leaves a connect the server refused at that", async () => {
    const refused = { code: "not_found", message: "Codex is not installed" }
    call.mockRejectedValue(refused)

    await expect(connect(new AbortController().signal)).rejects.toBe(refused)

    expect(call).toHaveBeenCalledTimes(1)
  })
})

describe("following a conversation", () => {
  const signal = new AbortController().signal
  const ON_CODEX = {
    ...OPENED,
    agentType: "codex",
    agentInstance: "codex@work",
  }

  beforeEach(() => {
    call.mockReset().mockResolvedValue(ON_CODEX)
    isDesktop.mockReturnValue(false)
  })

  it.each([
    ["over a network", false, "acp_open_connection"],
    ["on the desktop", true, "acp_connect"],
  ])("is told what the connection runs on %s", async (_, desktop, command) => {
    isDesktop.mockReturnValue(desktop)
    const ask = { requestId: "r-1", signal, follow: true }

    await expect(
      acpConnect("claude_code", "/repo", "s-1", null, null, 7, null, ask)
    ).resolves.toEqual(ON_CODEX)

    expect(call.mock.lastCall?.[0]).toBe(command)
    expect(call.mock.lastCall?.[1]).toMatchObject({
      agentType: "claude_code",
      conversationId: 7,
      follow: true,
    })
  })

  it("asks as before when it doesn't", async () => {
    await connect(signal)
    expect(call.mock.lastCall?.[1]).not.toHaveProperty("follow")

    call.mockResolvedValue(null)
    await acpFindConnectionForConversation(7, "s-1", "codex")
    expect(call).toHaveBeenLastCalledWith(
      "acp_find_connection_for_conversation",
      { conversationId: 7, sessionId: "s-1", agentType: "codex" },
      undefined
    )
  })

  it("looks up what it runs on, live or not", async () => {
    const standing = {
      connection_id: null,
      event_seq: 0,
      agent_type: "codex",
      agent_instance: "codex",
    }
    call.mockResolvedValue(standing)

    const found = await acpFollowConversation(7, "s-1", "claude_code")

    expect(found).toEqual(standing)
    expect(call).toHaveBeenLastCalledWith(
      "acp_find_connection_for_conversation",
      {
        conversationId: 7,
        sessionId: "s-1",
        agentType: "claude_code",
        follow: true,
      },
      undefined
    )
  })
})
