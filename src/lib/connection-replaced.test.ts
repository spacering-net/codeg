import { describe, expect, it } from "vitest"

import {
  ConnectionReplacedError,
  asConnectionReplacedError,
} from "./connection-replaced"

describe("asConnectionReplacedError", () => {
  it("reads the Tauri rejection (the bare Display string) and its conversation", () => {
    const err = asConnectionReplacedError(
      "the conversation goes on at another connection (conversation 12)"
    )
    expect(err).toBeInstanceOf(ConnectionReplacedError)
    expect(err?.conversationId).toBe(12)
  })

  it("reads the web rejection (an AppCommandError body)", () => {
    const err = asConnectionReplacedError({
      code: "invalid_input",
      message:
        "the conversation goes on at another connection (conversation 3)",
    })
    expect(err?.conversationId).toBe(3)
  })

  it("keeps the marker even if the conversation is not named", () => {
    expect(
      asConnectionReplacedError(
        "the conversation goes on at another connection"
      )?.conversationId
    ).toBeNull()
  })

  it("passes an already-typed error through", () => {
    const typed = new ConnectionReplacedError(5)
    expect(asConnectionReplacedError(typed)).toBe(typed)
  })

  it("is null for any other failure", () => {
    expect(asConnectionReplacedError("connection not found: c-1")).toBeNull()
    expect(asConnectionReplacedError(new Error("boom"))).toBeNull()
    expect(asConnectionReplacedError(null)).toBeNull()
  })
})
