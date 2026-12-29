import { describe, expect, it } from "vitest"

import {
  type ConnectRequest,
  connectionOnRequestedSource,
  requestedSource,
  sameConnectRequest,
  sourceArgument,
  sourceToReopen,
} from "./connection"

const draft: ConnectRequest = { agentType: "codex", workingDir: "/repo" }

describe("the source a connect asks for", () => {
  it("is what was picked by hand, and nothing without a pick", () => {
    const pick = (agentInstance: string) =>
      requestedSource({ ...draft, agentInstance })
    expect(pick("codex@work")).toBe("codex@work")
    // The one with the agent's own settings is picked like any other.
    expect(pick("codex")).toBe("codex")
    expect(requestedSource(draft)).toBe(undefined)
  })

  it("is left to the row once the conversation has one", () => {
    expect(
      requestedSource({
        ...draft,
        agentInstance: "codex@work",
        conversationId: 7,
      })
    ).toBe(undefined)
  })

  it("tells two requests apart", () => {
    const work = { ...draft, agentInstance: "codex@work" }
    expect(sameConnectRequest(work, { ...work })).toBe(true)
    expect(sameConnectRequest(work, draft)).toBe(false)
    expect(
      sameConnectRequest(draft, { ...draft, agentInstance: "codex" })
    ).toBe(false)
  })

  it("leaves the agent to the row as well", () => {
    const row = { ...draft, sessionId: "s1", conversationId: 7 }
    const stale: ConnectRequest = { ...row, agentType: "claude_code" }
    expect(sameConnectRequest(row, stale)).toBe(true)
    expect(sameConnectRequest(row, { ...stale, conversationId: 8 })).toBe(false)
    expect(sameConnectRequest(draft, { ...draft, agentType: "pi" })).toBe(false)
  })

  it("keeps a live connection only on the one asked for", () => {
    const byTheRules = {}
    const onWork = { agentInstance: "codex@work" }
    const work = { ...draft, agentInstance: "codex@work" }
    expect(connectionOnRequestedSource(byTheRules, draft)).toBe(true)
    expect(connectionOnRequestedSource(onWork, work)).toBe(true)
    expect(connectionOnRequestedSource(byTheRules, work)).toBe(false)
    expect(connectionOnRequestedSource(onWork, draft)).toBe(false)
    // The row decides: whatever it runs on is right.
    expect(
      connectionOnRequestedSource(onWork, { ...draft, conversationId: 7 })
    ).toBe(true)
  })

  it("is asked for again on a rebuild until the session has a row", () => {
    const conn = { agentInstance: "codex@work", sessionId: "s1" }
    expect(sourceToReopen({ ...conn, hasPrompted: false })).toBe("codex@work")
    expect(sourceToReopen({ ...conn, hasPrompted: true })).toBe(undefined)
  })

  it("adds an argument only when there is one", () => {
    expect(sourceArgument("codex@work")).toEqual(["codex@work"])
    expect(sourceArgument(undefined)).toEqual([])
  })
})
