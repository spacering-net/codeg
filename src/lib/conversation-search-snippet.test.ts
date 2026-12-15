import { describe, expect, it } from "vitest"
import { splitMarkedSnippet } from "./conversation-search-snippet"

describe("splitMarkedSnippet", () => {
  it("splits multiple marked spans safely", () => {
    expect(
      splitMarkedSnippet(
        "…修复[[mark]]登录[[/mark]]超时：Retry [[mark]]timeout[[/mark]]…"
      )
    ).toEqual([
      { text: "…修复", marked: false },
      { text: "登录", marked: true },
      { text: "超时：Retry ", marked: false },
      { text: "timeout", marked: true },
      { text: "…", marked: false },
    ])
  })

  it("handles plain text and empty strings", () => {
    expect(splitMarkedSnippet("")).toEqual([])
    expect(splitMarkedSnippet("plain text")).toEqual([
      { text: "plain text", marked: false },
    ])
  })
})
