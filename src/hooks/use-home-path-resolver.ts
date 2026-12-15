import { useCallback, useEffect, useRef } from "react"
import { getHomeDirectory } from "@/lib/api"
import { expandTildeFsPath, isTildeFsPath } from "@/lib/path-utils"

/**
 * Per-session home-directory resolver for directory/file browser dialogs.
 *
 * Caches `getHomeDirectory()` for the duration of an `active` session and
 * drops the cache whenever the session opens or closes, so switching between
 * local and remote connections never reuses a previous host's home directory.
 */
export function useHomePathResolver(active: boolean) {
  const homeDirRef = useRef<string | null>(null)
  const sessionGenRef = useRef(0)
  const prevActiveRef = useRef(active)

  useEffect(() => {
    if (prevActiveRef.current !== active) {
      prevActiveRef.current = active
      sessionGenRef.current += 1
      homeDirRef.current = null
    }
  }, [active])

  const loadHomeDir = useCallback(async (): Promise<string> => {
    const gen = sessionGenRef.current
    const home = await getHomeDirectory()
    if (gen === sessionGenRef.current) {
      homeDirRef.current = home
    }
    return home
  }, [])

  const resolvePath = useCallback(
    async (rawPath: string): Promise<string> => {
      const trimmed = rawPath.trim()
      if (!isTildeFsPath(trimmed)) return trimmed
      try {
        const home = homeDirRef.current ?? (await loadHomeDir())
        return expandTildeFsPath(trimmed, home)
      } catch {
        return trimmed
      }
    },
    [loadHomeDir]
  )

  return { loadHomeDir, resolvePath }
}
