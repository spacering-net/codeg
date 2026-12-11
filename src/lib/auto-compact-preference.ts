"use client"

import { useCallback, useSyncExternalStore } from "react"
import {
  AUTO_COMPACT_DEFAULT_PERCENT,
  AUTO_COMPACT_MAX_PERCENT,
  AUTO_COMPACT_MIN_PERCENT,
} from "@/lib/constants"

/**
 * Per-conversation auto-compaction threshold, as a percentage of that
 * session's own context window.
 *
 * A single absolute token count cannot serve every agent: 80k is 40 % of a
 * 200k Claude window but only 8 % of a 1M one, so the same default compacts a
 * large model long before it needs to. The threshold is therefore a ratio of
 * the window the session actually reports, stored per conversation so one
 * long-running chat can compact earlier than another.
 *
 * Persisted in localStorage: it is a local display/agent preference, not
 * conversation content, and it must survive a tab sleep without a backend
 * migration. Unknown conversations use the default.
 */

const KEY_PREFIX = "codeg:auto-compact-percent:v1:"

const listeners = new Set<() => void>()

function storage(): Storage | null {
  try {
    return typeof window === "undefined" ? null : window.localStorage
  } catch {
    // Private mode / disabled storage: the preference simply does not persist.
    return null
  }
}

function keyFor(conversationId: number): string {
  return `${KEY_PREFIX}${conversationId}`
}

export function clampAutoCompactPercent(percent: number): number {
  if (!Number.isFinite(percent)) return AUTO_COMPACT_DEFAULT_PERCENT
  return Math.min(
    AUTO_COMPACT_MAX_PERCENT,
    Math.max(AUTO_COMPACT_MIN_PERCENT, Math.round(percent))
  )
}

/** The threshold for one conversation, clamped to a usable percentage. */
export function getAutoCompactPercent(conversationId: number | null): number {
  if (conversationId == null) return AUTO_COMPACT_DEFAULT_PERCENT
  const raw = storage()?.getItem(keyFor(conversationId))
  const parsed = raw == null ? Number.NaN : Number.parseInt(raw, 10)
  return Number.isFinite(parsed)
    ? clampAutoCompactPercent(parsed)
    : AUTO_COMPACT_DEFAULT_PERCENT
}

export function setAutoCompactPercent(
  conversationId: number | null,
  percent: number
): void {
  if (conversationId == null) return
  try {
    storage()?.setItem(
      keyFor(conversationId),
      String(clampAutoCompactPercent(percent))
    )
  } catch {
    // Quota/denied: keep the in-memory default rather than break the composer.
  }
  for (const listener of listeners) listener()
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

/** Reactive read of one conversation's configured percentage. */
export function useAutoCompactPercent(conversationId: number | null): number {
  const getSnapshot = useCallback(
    () => getAutoCompactPercent(conversationId),
    [conversationId]
  )
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}
