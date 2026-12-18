// @vitest-environment node

import { describe, expect, it } from "vitest"

import { classifyRequest, SHELL_ASSETS, type RequestFacts } from "./routing.ts"

const ORIGIN = "https://relay.example"

function req(path: string, overrides: Partial<RequestFacts> = {}) {
  const facts: RequestFacts = {
    url: ORIGIN + path,
    method: "GET",
    mode: "cors",
    destination: "",
    referrer: "",
    ...overrides,
  }
  return classifyRequest(facts, ORIGIN)
}

function navigation(path: string, referrer = "") {
  return req(path, { mode: "navigate", destination: "document", referrer })
}

describe("classifyRequest", () => {
  it("serves the Shell's own files from the cache", () => {
    for (const asset of SHELL_ASSETS) {
      if (asset === "/") continue
      expect(req(asset)).toEqual({ kind: "shell", asset })
    }
  })

  it("answers every Shell navigation with the Shell document", () => {
    expect(navigation("/")).toEqual({ kind: "shell", asset: "/" })
    expect(navigation("/__relay/switched")).toEqual({
      kind: "shell",
      asset: "/",
    })
    // Typed address, bookmark or scanned link to an App path.
    expect(navigation("/workspace?folder=1")).toEqual({
      kind: "shell",
      asset: "/",
    })
    // Arriving from another site.
    expect(navigation("/settings", "https://elsewhere.example/")).toEqual({
      kind: "shell",
      asset: "/",
    })
  })

  it("treats / as the Shell even when the App links to it", () => {
    expect(navigation("/", ORIGIN + "/workspace")).toEqual({
      kind: "shell",
      asset: "/",
    })
  })

  it("forwards a tab the App opened itself", () => {
    expect(navigation("/api/download", ORIGIN + "/workspace")).toEqual({
      kind: "forward",
    })
  })

  it("forwards the App frame and its requests", () => {
    expect(req("/", { mode: "navigate", destination: "iframe" })).toEqual({
      kind: "forward",
    })
    expect(req("/_next/static/chunks/main.js")).toEqual({ kind: "forward" })
    expect(req("/api/folders", { method: "POST" })).toEqual({
      kind: "forward",
    })
  })

  it("forwards non-GET navigations", () => {
    const post = { method: "POST", mode: "navigate", destination: "document" }
    expect(req("/login", post)).toEqual({ kind: "forward" })
  })

  it("leaves the relay's own endpoints to the network", () => {
    for (const path of ["/v1", "/v1/devices", "/healthz", "/metrics"]) {
      expect(req(path)).toEqual({ kind: "network" })
      expect(navigation(path)).toEqual({ kind: "network" })
    }
  })

  it("never lets the App register a worker", () => {
    expect(req("/sw.js")).toEqual({ kind: "network" })
  })

  it("does not forward other paths that look relay-ish", () => {
    expect(req("/v10")).toEqual({ kind: "forward" })
    expect(req("/healthz/x")).toEqual({ kind: "forward" })
  })

  it("leaves unknown /__relay/ subresources and writes alone", () => {
    expect(req("/__relay/other.js")).toEqual({ kind: "network" })
    expect(req("/__relay/shell.js", { method: "POST" })).toEqual({
      kind: "network",
    })
  })

  it("ignores other origins", () => {
    const facts: RequestFacts = {
      url: "https://cdn.example/x.png",
      method: "GET",
      mode: "no-cors",
      destination: "image",
      referrer: "",
    }
    expect(classifyRequest(facts, ORIGIN)).toEqual({ kind: "network" })
  })
})
