/**
 * The Shell's own files in the worker: precached on install, then served
 * cache first and refreshed from the relay in the background.
 *
 * The cache only ever helps: a cache that cannot be opened, read or written
 * (storage pressure, a browser that refuses it) never fails the install or
 * turns an answer the relay did give into an error.
 */
import { SHELL_CACHE } from "./cache.ts"

export interface ShellCacheDeps {
  caches: Pick<CacheStorage, "open">
  fetch: (request: Request) => Promise<Response>
  /** The request that fetches `asset` from the relay. */
  request: (asset: string) => Request
}

function isCacheableShellResponse(response: Response): boolean {
  return response.ok && !response.redirected && response.type === "basic"
}

async function openShellCache(deps: ShellCacheDeps): Promise<Cache | null> {
  try {
    return await deps.caches.open(SHELL_CACHE)
  } catch {
    return null
  }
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
        if (isCacheableShellResponse(response)) {
          await cache.put(asset, response)
        }
      } catch {
        // Served from the network on first use instead.
      }
    })
  )
}

/**
 * Answers a Shell file from the cache (refreshing it in the background), or
 * from the relay on a miss. `offline` is the answer when neither has it.
 */
export async function serveShellAsset(
  asset: string,
  deps: ShellCacheDeps & {
    waitUntil: (promise: Promise<unknown>) => void
    offline: () => Response
  }
): Promise<Response> {
  const cache = await openShellCache(deps)
  const cached = cache
    ? await cache
        .match(asset, { ignoreSearch: true, ignoreVary: true })
        .catch(() => undefined)
    : undefined
  const refresh = deps.fetch(deps.request(asset)).then((response) => {
    if (cache && isCacheableShellResponse(response)) {
      deps.waitUntil(cache.put(asset, response.clone()).catch(() => undefined))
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
