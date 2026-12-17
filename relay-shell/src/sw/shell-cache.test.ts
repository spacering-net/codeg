// @vitest-environment node

import { describe, expect, it } from "vitest"

import {
  parseShellDigests,
  precacheShell,
  serveShellAsset,
  type ShellCacheDeps,
  type ShellDigests,
} from "./shell-cache.ts"

/** A `basic` response, as the relay's same-origin answers are. */
function basic(body: string): Response {
  const response = new Response(body)
  Object.defineProperty(response, "type", { value: "basic" })
  return response
}

function brokenCache(): Cache {
  const fail = () => Promise.reject(new Error("QuotaExceededError"))
  return { match: fail, put: fail } as unknown as Cache
}

function deps(
  open: () => Promise<Cache>,
  fetch: () => Promise<Response> = async () => basic("fresh"),
  digests: ShellDigests | null = null
): ShellCacheDeps {
  return {
    caches: { open },
    fetch,
    request: (asset) => new Request(new URL(asset, "https://relay.example")),
    digests,
  }
}

async function sha256Hex(text: string): Promise<string> {
  const bytes = new TextEncoder().encode(text)
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))
  return Array.from(digest, (b) => b.toString(16).padStart(2, "0")).join("")
}

/** A cache backed by a map, recording deletions. */
function memoryCache(entries: [string, Response][] = []) {
  const stored = new Map<string, Response>(entries)
  const deleted: string[] = []
  const cache = {
    match: async (asset: string) => stored.get(asset)?.clone(),
    put: async (asset: string, response: Response) => {
      stored.set(asset, response)
    },
    delete: async (asset: string) => {
      deleted.push(asset)
      return stored.delete(asset)
    },
  } as unknown as Cache
  return { cache, stored, deleted }
}

/** Waits for background work, including work it starts in turn. */
async function settle(pending: Promise<unknown>[]): Promise<void> {
  for (let i = 0; i < 4; i++) await Promise.all(pending)
}

function serving(base: ShellCacheDeps) {
  const pending: Promise<unknown>[] = []
  return {
    pending,
    deps: {
      ...base,
      waitUntil: (p: Promise<unknown>) => void pending.push(p),
      offline: () => new Response("offline", { status: 503 }),
    },
  }
}

describe("precacheShell", () => {
  it("does not fail when the cache cannot be opened", async () => {
    const broken = deps(() => Promise.reject(new Error("no caches")))
    await expect(precacheShell(["/"], broken)).resolves.toBeUndefined()
  })

  it("does not fail when storing fails", async () => {
    const broken = deps(async () => brokenCache())
    await expect(precacheShell(["/", "/a"], broken)).resolves.toBeUndefined()
  })
})

describe("serveShellAsset", () => {
  it("answers from the relay when the cache cannot be opened", async () => {
    const s = serving(deps(() => Promise.reject(new Error("no caches"))))
    const response = await serveShellAsset("/", s.deps)
    expect(response.status).toBe(200)
    expect(await response.text()).toBe("fresh")
  })

  it("keeps the relay's answer when storing it fails", async () => {
    const s = serving(deps(async () => brokenCache()))
    const response = await serveShellAsset("/", s.deps)
    expect(response.status).toBe(200)
    expect(await response.text()).toBe("fresh")
    await Promise.all(s.pending)
  })

  it("is offline only when neither the cache nor the relay answers", async () => {
    const s = serving(
      deps(
        async () => brokenCache(),
        () => Promise.reject(new TypeError("Failed to fetch"))
      )
    )
    expect((await serveShellAsset("/", s.deps)).status).toBe(503)
  })

  it("serves a cached copy and refreshes it in the background", async () => {
    const stored = new Map<string, Response>([["/", basic("cached")]])
    const cache = {
      match: async (asset: string) => stored.get(asset)?.clone(),
      put: async (asset: string, response: Response) => {
        stored.set(asset, response)
      },
    } as unknown as Cache
    const s = serving(deps(async () => cache))
    const response = await serveShellAsset("/", s.deps)
    expect(await response.text()).toBe("cached")
    await Promise.all(s.pending)
    await Promise.all(s.pending)
    expect(await stored.get("/")?.text()).toBe("fresh")
  })

  it("serves a cached copy that matches the build, without asking", async () => {
    const digests = { "/": await sha256Hex("good") }
    const { cache } = memoryCache([["/", basic("good")]])
    let fetched = 0
    const s = serving(
      deps(
        async () => cache,
        async () => {
          fetched++
          return basic("fresh")
        },
        digests
      )
    )
    const response = await serveShellAsset("/", s.deps)
    expect(await response.text()).toBe("good")
    await settle(s.pending)
    expect(fetched).toBe(0)
  })

  it("throws away a cached copy that does not match the build", async () => {
    const digests = { "/__relay/shell.js": await sha256Hex("good") }
    const mem = memoryCache([["/__relay/shell.js", basic("forged")]])
    const s = serving(
      deps(
        async () => mem.cache,
        async () => basic("good"),
        digests
      )
    )
    const response = await serveShellAsset("/__relay/shell.js", s.deps)
    expect(await response.text()).toBe("good")
    await settle(s.pending)
    expect(mem.deleted).toEqual(["/__relay/shell.js"])
    expect(await mem.stored.get("/__relay/shell.js")?.text()).toBe("good")
  })

  it("serves but does not store a relay answer of another build", async () => {
    const digests = { "/": await sha256Hex("this build") }
    const mem = memoryCache()
    const s = serving(
      deps(
        async () => mem.cache,
        async () => basic("newer build"),
        digests
      )
    )
    const response = await serveShellAsset("/", s.deps)
    expect(await response.text()).toBe("newer build")
    await settle(s.pending)
    expect(mem.stored.has("/")).toBe(false)
  })

  it("never serves an asset the hash table does not list from the cache", async () => {
    const mem = memoryCache([["/x", basic("cached")]])
    const s = serving(
      deps(
        async () => mem.cache,
        async () => basic("net"),
        {}
      )
    )
    expect(await (await serveShellAsset("/x", s.deps)).text()).toBe("net")
  })
})

describe("precacheShell with hashes", () => {
  it("stores only the files that match the build", async () => {
    const digests = {
      "/": await sha256Hex("/"),
      "/a": await sha256Hex("not what the relay sends"),
    }
    const mem = memoryCache()
    await precacheShell(
      ["/", "/a"],
      deps(
        async () => mem.cache,
        async () => basic("/"),
        digests
      )
    )
    expect([...mem.stored.keys()]).toEqual(["/"])
  })
})

describe("parseShellDigests", () => {
  it("reads the injected table and drops malformed entries", () => {
    const good = "a".repeat(64)
    const raw = JSON.stringify({ "/": good, "/b": "XYZ", "/c": 5 })
    expect(parseShellDigests(raw)).toEqual({ "/": good })
  })

  it("is null without a usable table", () => {
    expect(parseShellDigests(undefined)).toBeNull()
    expect(parseShellDigests("not json")).toBeNull()
    expect(parseShellDigests("[]")).toBeNull()
    expect(parseShellDigests("null")).toBeNull()
  })
})
