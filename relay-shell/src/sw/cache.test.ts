// @vitest-environment node

import { describe, expect, it } from "vitest"

import {
  isCacheableStatic,
  isStorableStatic,
  nextCacheName,
  SHELL_CACHE,
  staleNextCaches,
  staleShellCaches,
} from "./cache.ts"

describe("build caches", () => {
  it("names one cache per Host build", () => {
    expect(nextCacheName("abc")).toBe("codeg-relay-next-abc")
    expect(nextCacheName("a/b")).toBe("codeg-relay-next-a%2Fb")
  })

  it("finds the caches of other builds", () => {
    const names = [
      SHELL_CACHE,
      nextCacheName("old"),
      nextCacheName("new"),
      "unrelated",
    ]
    expect(staleNextCaches(names, "new")).toEqual([nextCacheName("old")])
  })

  it("finds the caches of other Shell versions", () => {
    const names = [SHELL_CACHE, "codeg-relay-shell-v0", nextCacheName("x")]
    expect(staleShellCaches(names)).toEqual(["codeg-relay-shell-v0"])
  })
})

describe("isCacheableStatic", () => {
  it("caches whole GETs of /_next/static only", () => {
    const chunk = "/_next/static/c/app.js"
    expect(isCacheableStatic("GET", chunk, false)).toBe(true)
    expect(isCacheableStatic("GET", chunk, true)).toBe(false)
    expect(isCacheableStatic("POST", chunk, false)).toBe(false)
    expect(isCacheableStatic("GET", "/_next/data/x.json", false)).toBe(false)
    expect(isCacheableStatic("GET", "/api/static/x", false)).toBe(false)
  })
})

describe("isStorableStatic", () => {
  it("stores plain 200 answers", () => {
    expect(isStorableStatic(200, new Headers())).toBe(true)
  })

  it("skips partial, failed and no-store answers", () => {
    const partial = new Headers({ "content-range": "bytes 0-1/10" })
    expect(isStorableStatic(200, partial)).toBe(false)
    expect(isStorableStatic(206, new Headers())).toBe(false)
    expect(isStorableStatic(404, new Headers())).toBe(false)
    const noStore = new Headers({ "cache-control": "private, No-Store" })
    expect(isStorableStatic(200, noStore)).toBe(false)
  })
})
