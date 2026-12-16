// @vitest-environment node

import { describe, expect, it } from "vitest"

import {
  buildHeaders,
  exceedsLimit,
  headerPairs,
  isForwardableStatus,
  isNullBodyStatus,
  planRequestBody,
  responseHasNoBody,
  setHeaderPair,
} from "./body.ts"

describe("planRequestBody", () => {
  const base = { contentLength: null, hasStream: true, limit: 100 }

  it("sends no body for GET and HEAD", () => {
    expect(planRequestBody({ ...base, method: "GET" })).toEqual({
      kind: "none",
    })
    expect(planRequestBody({ ...base, method: "head" })).toEqual({
      kind: "none",
    })
  })

  it("streams when the browser offers a body stream", () => {
    expect(planRequestBody({ ...base, method: "POST" })).toEqual({
      kind: "stream",
    })
  })

  it("buffers when it does not", () => {
    const plan = planRequestBody({ ...base, method: "PUT", hasStream: false })
    expect(plan).toEqual({ kind: "buffer" })
  })

  it("refuses a declared length over the limit up front", () => {
    const over = { ...base, method: "POST", contentLength: "101" }
    expect(planRequestBody(over)).toEqual({ kind: "too_large" })
    const at = { ...base, method: "POST", contentLength: "100" }
    expect(planRequestBody(at)).toEqual({ kind: "stream" })
  })

  it("ignores a malformed length and counts instead", () => {
    const odd = { ...base, method: "POST", contentLength: "1e9" }
    expect(planRequestBody(odd)).toEqual({ kind: "stream" })
  })
})

describe("exceedsLimit", () => {
  it("allows exactly the limit", () => {
    expect(exceedsLimit(100, 100)).toBe(false)
    expect(exceedsLimit(101, 100)).toBe(true)
  })
})

describe("null bodies", () => {
  it("knows the null-body statuses", () => {
    for (const status of [204, 205, 304]) {
      expect(isNullBodyStatus(status)).toBe(true)
    }
    for (const status of [200, 206, 301, 404]) {
      expect(isNullBodyStatus(status)).toBe(false)
    }
  })

  it("gives HEAD no body whatever the status", () => {
    expect(responseHasNoBody("HEAD", 200)).toBe(true)
    expect(responseHasNoBody("GET", 204)).toBe(true)
    expect(responseHasNoBody("GET", 200)).toBe(false)
  })
})

describe("isForwardableStatus", () => {
  it("accepts 200..599 integers only", () => {
    for (const status of [200, 299, 404, 599]) {
      expect(isForwardableStatus(status)).toBe(true)
    }
    for (const status of [0, 101, 199, 600, 200.5, "200", null]) {
      expect(isForwardableStatus(status)).toBe(false)
    }
  })
})

describe("headers", () => {
  it("drops headers the Fetch API refuses and keeps the rest", () => {
    const headers = buildHeaders([
      ["content-type", "text/plain"],
      ["bad name", "x"],
      ["x-ok", "1"],
      ["x-bad", "a\nb"],
    ])
    expect(headers.get("content-type")).toBe("text/plain")
    expect(headers.get("x-ok")).toBe("1")
    expect(headers.has("x-bad")).toBe(false)
  })

  it("round-trips through pairs", () => {
    const headers = new Headers({ "x-a": "1", "content-type": "text/html" })
    expect(headerPairs(headers)).toEqual([
      ["content-type", "text/html"],
      ["x-a", "1"],
    ])
  })

  it("replaces a header in a pair list case-insensitively", () => {
    const pairs: [string, string][] = [
      ["Accept", "text/html"],
      ["x-a", "1"],
    ]
    expect(setHeaderPair(pairs, "accept", "*/*")).toEqual([
      ["x-a", "1"],
      ["accept", "*/*"],
    ])
  })
})
