"use client"

import { useCallback, useEffect, useState } from "react"

import { toErrorMessage } from "@/lib/app-error"

/**
 * What something shown for a moment has to know first: read when it mounts,
 * and again with `retry` after that failed. `read` must stay the same function
 * for as long as it asks for the same.
 */
export function useRead<T>(read: () => Promise<T>): {
  /** `null` until it was read. */
  value: T | null
  /** Why the last try failed; `null` while one is under way. */
  error: string | null
  retry: () => void
} {
  const [value, setValue] = useState<T | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [tries, setTries] = useState(1)
  useEffect(() => {
    let live = true
    read().then(
      (answer) => {
        if (live) setValue(answer)
      },
      (failure: unknown) => {
        if (live) setError(toErrorMessage(failure))
      }
    )
    return () => {
      live = false
    }
  }, [read, tries])
  const retry = useCallback(() => {
    setError(null)
    setTries((n) => n + 1)
  }, [])
  return { value, error, retry }
}
