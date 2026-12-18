import { describe, expect, it } from "vitest"

import {
  explicitEntrySearch,
  mobileHref,
  parseMobileLocation,
  type MobileLocation,
} from "./mobile-location"

describe("parseMobileLocation", () => {
  it("lands on the inbox with nothing to go on", () => {
    expect(parseMobileLocation("")).toEqual({ tab: "inbox", view: null })
  })

  it.each<[string, MobileLocation]>([
    ["?tab=sessions", { tab: "sessions", view: null }],
    ["?tab=me&v=conv&id=12", { tab: "me", view: { v: "conv", id: 12 } }],
    [
      "?v=new&folderId=3",
      { tab: "inbox", view: { v: "new", folderId: 3, chat: false } },
    ],
    [
      "?v=new&chat=1&folderId=3",
      { tab: "inbox", view: { v: "new", folderId: null, chat: true } },
    ],
    [
      "?v=files&id=4&t=changes",
      { tab: "inbox", view: { v: "files", id: 4, t: "changes" } },
    ],
    [
      "?v=files&id=4&t=nope",
      { tab: "inbox", view: { v: "files", id: 4, t: "session_details" } },
    ],
    [
      "?v=page&route=forge",
      { tab: "inbox", view: { v: "page", route: "forge", ext: null } },
    ],
    [
      "?v=page&route=extension&ext=a.b",
      { tab: "inbox", view: { v: "page", route: "extension", ext: "a.b" } },
    ],
    [
      "?v=task-settings&folderId=global",
      { tab: "inbox", view: { v: "task-settings", folderId: "global" } },
    ],
  ])("reads %s", (search, expected) => {
    expect(parseMobileLocation(search)).toEqual(expected)
  })

  it.each([
    "?tab=desk",
    "?v=conv",
    "?v=conv&id=0",
    "?v=conv&id=-3",
    "?v=conv&id=1.5",
    "?v=conv&id=12abc",
    "?v=new",
    "?v=page&route=conversations",
    "?v=page&route=personalAgent",
    "?v=task-settings&folderId=x",
    "?v=settings",
  ])("falls back to the tab root on %s", (search) => {
    expect(parseMobileLocation(search).view).toBeNull()
  })
})

describe("mobileHref", () => {
  it.each([
    "?tab=inbox",
    "?tab=me&v=conv&id=12",
    "?tab=sessions&v=new&folderId=3",
    "?tab=sessions&v=new&chat=1",
    "?tab=inbox&v=files&id=4&t=git_log",
    "?tab=me&v=page&route=extension&ext=x.y",
    "?tab=tasks&v=task-settings&folderId=global",
  ])("writes back what it read: %s", (search) => {
    expect(mobileHref(parseMobileLocation(search))).toBe(`/mobile${search}`)
  })
})

describe("entry parameters", () => {
  it("opens the assistant tab for `pa` and the Harness page for `harness`", () => {
    expect(parseMobileLocation("?pa=settings")).toEqual({
      tab: "assistant",
      view: null,
    })
    expect(parseMobileLocation("?harness=x%2Fy")).toEqual({
      tab: "inbox",
      view: { v: "page", route: "harness", ext: null },
    })
    // A place the address states wins.
    expect(parseMobileLocation("?tab=me&pa=settings").tab).toBe("me")
    expect(parseMobileLocation("?v=conv&id=3&harness=x").view).toEqual({
      v: "conv",
      id: 3,
    })
  })

  it.each([
    ["?pa=settings", "?tab=assistant&pa=settings"],
    ["?harness=a%2Fb", "?tab=inbox&v=page&route=harness&harness=a%2Fb"],
    [
      "?folderId=7&conversationId=42&agent=codex",
      "?tab=inbox&folderId=7&conversationId=42&agent=codex",
    ],
    ["?srn=ok", "?tab=inbox&srn=ok"],
    ["", "?tab=inbox"],
  ])("writes out the place %s stands for, keeping the rest", (from, to) => {
    expect(explicitEntrySearch(from)).toBe(to)
  })

  it("leaves an address that already says where it is", () => {
    expect(explicitEntrySearch("?tab=me&v=conv&id=2")).toBeNull()
    expect(explicitEntrySearch("?tab=assistant&pa=x")).toBeNull()
  })
})
