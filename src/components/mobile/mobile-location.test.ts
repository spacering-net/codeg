import { describe, expect, it } from "vitest"

import {
  explicitEntrySearch,
  levelAboveOf,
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
    [
      "?tab=conversations&search=1",
      { tab: "conversations", view: null, search: true },
    ],
    [
      "?search=1&v=conv&id=4",
      { tab: "conversations", view: { v: "conv", id: 4 }, search: true },
    ],
    // Only the conversations have one.
    ["?tab=tasks&search=1", { tab: "tasks", view: null }],
    ["?search=loader", { tab: "conversations", view: null }],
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
    [
      "?tab=settings&v=settings&s=logs",
      { tab: "settings", view: { v: "settings", section: "logs", sub: null } },
    ],
    // A drill-down is passed through unchecked; the page checks it.
    [
      "?tab=settings&v=settings&s=agents&sub=claude_code",
      {
        tab: "settings",
        view: { v: "settings", section: "agents", sub: "claude_code" },
      },
    ],
    [
      "?tab=settings&v=settings&s=quick-messages&sub=",
      {
        tab: "settings",
        view: { v: "settings", section: "quick-messages", sub: null },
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
    "?v=settings&s=",
    "?v=settings&s=nope",
    "?v=settings&s=toString",
    // Keyboard shortcuts are not on the phone.
    "?v=settings&s=shortcuts",
    "?v=settings&s=shortcuts&sub=x",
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
    "?tab=settings&v=settings&s=system",
    "?tab=settings&v=settings&s=agents&sub=claude_code",
    "?tab=conversations&v=settings&s=agents&sub=a%2Fb",
    "?tab=conversations&search=1",
    "?tab=conversations&search=1&v=conv&id=12",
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
    expect(explicitEntrySearch("?tab=conversations&search=1")).toBeNull()
    expect(
      explicitEntrySearch("?tab=settings&v=settings&s=agents&sub=codex")
    ).toBeNull()
  })

  it("keeps a Settings page's place and drops what is not one", () => {
    expect(explicitEntrySearch("?v=settings&s=general&sub=x&srn=ok")).toBe(
      "?tab=conversations&v=settings&s=general&sub=x&srn=ok"
    )
    // Not a page here: the parameters go with the place they did not make.
    expect(explicitEntrySearch("?tab=settings&v=settings&s=shortcuts")).toBe(
      "?tab=settings"
    )
  })
})

describe("levelAboveOf", () => {
  it.each([
    ["claude_code/claude_code@work", "claude_code"],
    ["claude_code", null],
    ["claude_code/", "claude_code"],
    ["/x", null],
  ])("leads from %s to %s", (sub, above) => {
    expect(levelAboveOf({ v: "settings", section: "agents", sub })).toEqual({
      v: "settings",
      section: "agents",
      sub: above,
    })
  })

  it("has none above a page's top or another screen", () => {
    expect(
      levelAboveOf({ v: "settings", section: "agents", sub: null })
    ).toBeNull()
    expect(levelAboveOf({ v: "conv", id: 7 })).toBeNull()
    expect(levelAboveOf(null)).toBeNull()
  })
})
