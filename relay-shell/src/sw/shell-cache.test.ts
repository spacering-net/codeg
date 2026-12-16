// @vitest-environment node

import { describe, expect, it } from "vitest"

import {
  precacheShell,
  serveShellAsset,
  type ShellCacheDeps,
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
  fetch: () => Promise<Response> = async () => basic("fresh")
): ShellCacheDeps {
  return {
    caches: { open },
    fetch,
    request: (asset) => new Request(new URL(asset, "https://relay.example")),
  }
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
})
