import { describe, expect, it } from "vitest"

import {
  explicitEntrySearch,
  mobileHref,
  parseMobileLocation,
  type MobileLocation,
} from "./mobile-location"

describe("parseMobileLocation", () => {
  it("lands on the conversations with nothing to go on", () => {
    expect(parseMobileLocation("")).toEqual({
      tab: "conversations",
      view: null,
    })
  })

  it.each<[string, MobileLocation]>([
    ["?tab=conversations", { tab: "conversations", view: null }],
    [
      "?tab=settings&v=conv&id=12",
      { tab: "settings", view: { v: "conv", id: 12 } },
    ],
    [
      "?v=new&folderId=3",
      { tab: "conversations", view: { v: "new", folderId: 3, chat: false } },
    ],
    [
      "?v=new&chat=1&folderId=3",
      { tab: "conversations", view: { v: "new", folderId: null, chat: true } },
    ],
    [
      "?tab=assistant&v=bot",
      { tab: "assistant", view: { v: "bot", id: null } },
    ],
    [
      "?tab=assistant&v=bot&id=5",
      { tab: "assistant", view: { v: "bot", id: 5 } },
    ],
    // "Files & changes" is a drawer over the conversation now.
    [
      "?v=files&id=4&t=changes",
      { tab: "conversations", view: { v: "conv", id: 4 } },
    ],
    [
      "?v=page&route=forge",
      { tab: "conversations", view: { v: "page", route: "forge", ext: null } },
    ],
    [
      "?v=page&route=extension&ext=a.b",
      {
        tab: "conversations",
        view: { v: "page", route: "extension", ext: "a.b" },
      },
    ],
    [
      "?v=task-settings&folderId=global",
      {
        tab: "conversations",
        view: { v: "task-settings", folderId: "global" },
      },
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
    // The project page is gone: its old addresses land on the tab root.
    "?v=place&folderId=3",
    "?v=page&route=conversations",
    "?v=page&route=personalAgent",
    "?v=task-settings&folderId=x",
    "?v=settings",
  ])("falls back to the tab root on %s", (search) => {
    expect(parseMobileLocation(search).view).toBeNull()
  })
})

describe("retired tabs", () => {
  it.each([
    ["?tab=sessions", "conversations"],
    ["?tab=inbox", "conversations"],
    ["?tab=me", "settings"],
    ["?tab=constructor", "conversations"],
    ["?tab=toString", "conversations"],
  ])("reads %s as the %s tab", (search, tab) => {
    expect(parseMobileLocation(search).tab).toBe(tab)
  })

  it("writes a retired tab's address over with the tab it became", () => {
    expect(explicitEntrySearch("?tab=sessions&v=conv&id=4")).toBe(
      "?tab=conversations&v=conv&id=4"
    )
    expect(explicitEntrySearch("?tab=me")).toBe("?tab=settings")
  })
})

describe("mobileHref", () => {
  it.each([
    "?tab=conversations",
    "?tab=settings&v=conv&id=12",
    "?tab=conversations&v=new&folderId=3",
    "?tab=conversations&v=new&chat=1",
    "?tab=assistant&v=bot",
    "?tab=assistant&v=bot&id=5",
    "?tab=settings&v=page&route=extension&ext=x.y",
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
      tab: "conversations",
      view: { v: "page", route: "harness", ext: null },
    })
    // A place the address states wins.
    expect(parseMobileLocation("?tab=settings&pa=settings").tab).toBe(
      "settings"
    )
    expect(parseMobileLocation("?v=conv&id=3&harness=x").view).toEqual({
      v: "conv",
      id: 3,
    })
  })

  it.each([
    ["?pa=settings", "?tab=assistant&pa=settings"],
    ["?harness=a%2Fb", "?tab=conversations&v=page&route=harness&harness=a%2Fb"],
    [
      "?folderId=7&conversationId=42&agent=codex",
      "?tab=conversations&folderId=7&conversationId=42&agent=codex",
    ],
    ["?srn=ok", "?tab=conversations&srn=ok"],
    ["", "?tab=conversations"],
  ])("writes out the place %s stands for, keeping the rest", (from, to) => {
    expect(explicitEntrySearch(from)).toBe(to)
  })

  it("leaves an address that already says where it is", () => {
    expect(explicitEntrySearch("?tab=settings&v=conv&id=2")).toBeNull()
    expect(explicitEntrySearch("?tab=assistant&pa=x")).toBeNull()
  })
})
