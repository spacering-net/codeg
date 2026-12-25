import { describe, expect, it } from "vitest"

import {
  accountArgument,
  accountToReopen,
  connectionOnRequestedAccount,
  requestedAccount,
  sameConnectRequest,
} from "./connection"

const draft = { agentType: "codex", workingDir: "/repo" } as const

describe("the account a connect asks for", () => {
  it("is a draft's added account, and nothing for the default one", () => {
    expect(requestedAccount({ ...draft, agentInstance: "codex@work" })).toBe(
      "codex@work"
    )
    expect(requestedAccount({ ...draft, agentInstance: "codex" })).toBe(
      undefined
    )
    expect(requestedAccount(draft)).toBe(undefined)
  })

  it("is left to the row once the conversation has one", () => {
    expect(
      requestedAccount({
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
    ).toBe(true)
  })

  it("keeps a live connection only on the account asked for", () => {
    const onDefault = { agentType: "codex" }
    const onWork = { agentType: "codex", agentInstance: "codex@work" }
    const work = { ...draft, agentInstance: "codex@work" }
    expect(connectionOnRequestedAccount(onWork, work)).toBe(true)
    expect(connectionOnRequestedAccount(onDefault, work)).toBe(false)
    expect(connectionOnRequestedAccount(onWork, draft)).toBe(false)
    // The row decides: whatever it runs on is right.
    expect(
      connectionOnRequestedAccount(onWork, { ...draft, conversationId: 7 })
    ).toBe(true)
  })

  it("is asked for again on a rebuild until the session has a row", () => {
    const conn = { agentInstance: "codex@work", sessionId: "s1" }
    expect(accountToReopen({ ...conn, hasPrompted: false })).toBe("codex@work")
    expect(accountToReopen({ ...conn, hasPrompted: true })).toBe(undefined)
  })

  it("adds an argument only when there is one", () => {
    expect(accountArgument("codex@work")).toEqual(["codex@work"])
    expect(accountArgument(undefined)).toEqual([])
  })
})
