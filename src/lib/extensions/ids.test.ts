import { describe, expect, it } from "vitest"

import {
  devInstanceOf,
  extensionIdOf,
  formatExtensionKey,
  formatPanelKey,
  isDevInstance,
  isExtensionId,
  isExtensionKey,
  isInstanceId,
  isPanelKey,
  panelKeyInstance,
  parseExtensionKey,
  parsePanelKey,
} from "./ids"

describe("extension ids", () => {
  it("accepts two lowercase segments and nothing else", () => {
    for (const ok of ["acme.board", "a.b", "acme-co.linear-board", "a1.b2"]) {
      expect(isExtensionId(ok)).toBe(true)
    }
    for (const bad of [
      "",
      "acme",
      "acme.board.x",
      "Acme.board",
      "-acme.board",
      "acme-.board",
      "acme.board-",
      "acme_x.board",
      "dev:acme.board",
      `${"a".repeat(40)}.${"b".repeat(30)}`,
    ]) {
      expect(isExtensionId(bad)).toBe(false)
    }
  })

  it("reads installed and development instances", () => {
    expect(isInstanceId("acme.board")).toBe(true)
    expect(isInstanceId("dev:acme.board")).toBe(true)
    expect(isInstanceId("dev:acme")).toBe(false)
    expect(isDevInstance("dev:acme.board")).toBe(true)
    expect(isDevInstance("acme.board")).toBe(false)
    expect(extensionIdOf("dev:acme.board")).toBe("acme.board")
    expect(extensionIdOf("acme.board")).toBe("acme.board")
    expect(devInstanceOf("acme.board")).toBe("dev:acme.board")
  })
})

describe("panel keys", () => {
  it("round-trips installed and development panels", () => {
    expect(formatPanelKey("acme.board", "board")).toBe("ext:acme.board:board")
    expect(parsePanelKey("ext:acme.board:board")).toEqual({
      instance: "acme.board",
      panel: "board",
    })
    const dev = formatPanelKey("dev:acme.board", "issue.view")
    expect(dev).toBe("ext:dev:acme.board:issue.view")
    expect(parsePanelKey(dev)).toEqual({
      instance: "dev:acme.board",
      panel: "issue.view",
    })
  })

  it("keeps everything after the instance as the id, colons included", () => {
    expect(parseExtensionKey("ext:acme.board:a:b")).toEqual({
      instance: "acme.board",
      id: "a:b",
    })
  })

  it("rejects what is not a key", () => {
    for (const bad of [
      "",
      "acme.board:board",
      "ext:acme.board",
      "ext:acme.board:",
      "ext:Acme.board:board",
      "ext:dev:acme:board",
      "session_details",
    ]) {
      expect(parsePanelKey(bad)).toBeNull()
      expect(isPanelKey(bad)).toBe(false)
      expect(isExtensionKey(bad)).toBe(false)
    }
    expect(isPanelKey(42)).toBe(false)
  })

  it("names the instance of a key", () => {
    expect(panelKeyInstance("ext:dev:acme.board:board")).toBe("dev:acme.board")
    expect(panelKeyInstance("files")).toBeNull()
    expect(formatExtensionKey("acme.theme", "dusk")).toBe("ext:acme.theme:dusk")
  })
})
