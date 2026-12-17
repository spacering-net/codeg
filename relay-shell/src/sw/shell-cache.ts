/**
 * The Shell's own files in the worker: precached on install, then served
 * cache first.
 *
 * The cache is not trusted. The App runs on the same origin, so a script in
 * it can write to any cache of this origin, a Shell file included, and a
 * forged `shell.js` served cache first would outlive the App page and even a
 * new pairing. The build therefore writes the SHA-256 of every Shell file
 * into the worker script (`scripts/build-relay-shell.mjs`), and a cached copy
 * is served only if it hashes to that value; anything else is thrown away and
 * the file comes from the relay. Since the hashes are part of the worker
 * script, every change to a Shell file is a new worker version, which the
 * browser installs (and precaches) on its next update check.
 *
 * The cache only ever helps: a cache that cannot be opened, read or written
 * (storage pressure, a browser that refuses it) never fails the install or
 * turns an answer the relay did give into an error.
 */
import { SHELL_CACHE } from "./cache.ts"

/** Shell asset path (`/`, `/__relay/shell.js`, …) → lowercase hex SHA-256. */
export type ShellDigests = Readonly<Record<string, string>>

export interface ShellCacheDeps {
  caches: Pick<CacheStorage, "open">
  fetch: (request: Request) => Promise<Response>
  /** The request that fetches `asset` from the relay. */
  request: (asset: string) => Request
  /**
   * The hashes built into this worker. `null` (tests, a worker built
   * without them) serves the cache unchecked and refreshes it from the
   * relay in the background, as before the hashes existed.
   */
  digests: ShellDigests | null
  /** SHA-256 of `bytes`, lowercase hex (WebCrypto by default). */
  sha256?: (bytes: ArrayBuffer) => Promise<string>
}

const HEX_SHA256 = /^[0-9a-f]{64}$/

/**
 * The hash table the build injected (a JSON string), or null when it is
 * missing or malformed. Entries that are not a lowercase hex SHA-256 are
 * dropped, so such a file is never served from the cache.
 */
export function parseShellDigests(raw: unknown): ShellDigests | null {
  if (typeof raw !== "string") return null
  let value: unknown
  try {
    value = JSON.parse(raw)
  } catch {
    return null
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return null
  }
  const out: Record<string, string> = {}
  for (const [path, digest] of Object.entries(value)) {
    if (typeof digest === "string" && HEX_SHA256.test(digest)) {
      out[path] = digest
    }
  }
  return out
}

async function webCryptoSha256(bytes: ArrayBuffer): Promise<string> {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))
  let hex = ""
  for (const byte of digest) hex += byte.toString(16).padStart(2, "0")
  return hex
}

function isCacheableShellResponse(response: Response): boolean {
  return response.ok && !response.redirected && response.type === "basic"
}

/**
 * Whether `response` is the build's `asset`. Without a hash table anything
 * passes; with one, an asset missing from it never does.
 */
async function matchesBuild(
  asset: string,
  response: Response,
  deps: ShellCacheDeps
): Promise<boolean> {
  const digests = deps.digests
  if (!digests) return true
  const expected = digests[asset]
  if (expected === undefined) return false
  try {
    const bytes = await response.clone().arrayBuffer()
    const actual = await (deps.sha256 ?? webCryptoSha256)(bytes)
    return actual === expected
  } catch {
    return false
  }
}

async function openShellCache(deps: ShellCacheDeps): Promise<Cache | null> {
  try {
    return await deps.caches.open(SHELL_CACHE)
  } catch {
    return null
  }
}

/** Stores a relay answer if it is a whole copy of this build's `asset`. */
async function store(
  cache: Cache,
  asset: string,
  response: Response,
  deps: ShellCacheDeps
): Promise<void> {
  if (!isCacheableShellResponse(response)) return
  // Copied before the first await: the browser may consume the original.
  const copy = response.clone()
  if (!(await matchesBuild(asset, copy, deps))) return
  await cache.put(asset, copy)
}

/** Fetches and stores `assets`; never rejects. */
export async function precacheShell(
  assets: readonly string[],
  deps: ShellCacheDeps
): Promise<void> {
  const cache = await openShellCache(deps)
  if (!cache) return
  await Promise.all(
    assets.map(async (asset) => {
      try {
        const response = await deps.fetch(deps.request(asset))
        await store(cache, asset, response, deps)
      } catch {
        // Served from the network on first use instead.
      }
    })
  )
}

/**
 * Answers a Shell file from the cache if the cached copy is this build's,
 * else from the relay (storing the answer if it is this build's). With no
 * hash table a cached copy is served as is and refreshed in the background.
 * `offline` is the answer when neither has it.
 *
 * A relay answer that is not this build's (the relay was updated before this
 * worker) is still served, just not stored: it comes from the relay itself,
 * and the browser picks up the matching worker on its next update check.
 */
export async function serveShellAsset(
  asset: string,
  deps: ShellCacheDeps & {
    waitUntil: (promise: Promise<unknown>) => void
    offline: () => Response
  }
): Promise<Response> {
  const cache = await openShellCache(deps)
  let cached = cache
    ? await cache
        .match(asset, { ignoreSearch: true, ignoreVary: true })
        .catch(() => undefined)
    : undefined
  if (cached && deps.digests) {
    if (await matchesBuild(asset, cached, deps)) return cached
    // Not this build's file (an older Shell's, or forged): never again.
    cached = undefined
    if (cache) {
      deps.waitUntil(
        cache
          .delete(asset, { ignoreSearch: true, ignoreVary: true })
          .catch(() => undefined)
      )
    }
  }
  const refresh = deps.fetch(deps.request(asset)).then((response) => {
    if (cache) {
      deps.waitUntil(
        store(cache, asset, response, deps).catch(() => undefined)
      )
    }
    return response
  })
  if (cached) {
    deps.waitUntil(refresh.catch(() => undefined))
    return cached
  }
  try {
    return await refresh
  } catch {
    return deps.offline()
  }
}
