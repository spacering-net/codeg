/**
 * Cache names and rules (pure helpers).
 *
 * Two kinds of caches: the Shell's own files, and the App's content-addressed
 * `/_next/static/*` files, kept per Host build so a Host update cannot serve
 * a stale chunk and an old build's files do not pile up.
 */

/** The Shell's files (`SHELL_ASSETS`). */
export const SHELL_CACHE = "codeg-relay-shell-v1"
const SHELL_CACHE_PREFIX = "codeg-relay-shell-"

const NEXT_CACHE_PREFIX = "codeg-relay-next-"

export function nextCacheName(buildId: string): string {
  return NEXT_CACHE_PREFIX + encodeURIComponent(buildId)
}

/** Build caches other than the current build's. */
export function staleNextCaches(
  names: readonly string[],
  buildId: string
): string[] {
  const keep = nextCacheName(buildId)
  return names.filter((n) => n.startsWith(NEXT_CACHE_PREFIX) && n !== keep)
}

/** Shell caches of other Shell versions. */
export function staleShellCaches(names: readonly string[]): string[] {
  return names.filter(
    (n) => n.startsWith(SHELL_CACHE_PREFIX) && n !== SHELL_CACHE
  )
}

/**
 * Only whole, plain GETs of `/_next/static/*` are cached: their names carry
 * a content hash, so a hit can never be stale within one build. A range
 * request would get (and store) a partial answer.
 */
export function isCacheableStatic(
  method: string,
  path: string,
  hasRange: boolean
): boolean {
  return (
    method.toUpperCase() === "GET" &&
    path.startsWith("/_next/static/") &&
    !hasRange
  )
}

/** A forwarded answer worth storing in the build cache. */
export function isStorableStatic(status: number, headers: Headers): boolean {
  if (status !== 200) return false
  if (headers.has("content-range")) return false
  const cc = headers.get("cache-control")?.toLowerCase() ?? ""
  return !cc.includes("no-store")
}
