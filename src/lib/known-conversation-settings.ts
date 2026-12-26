"use client"

/**
 * Remembers what the conversations opened here were last set to, so one shows
 * its own settings the moment it is opened again: the backend's record of
 * them takes a round trip, on a phone's network a slow one. That record then
 * replaces it.
 *
 * One localStorage key per backend, holding the conversations opened last. It
 * is read and written as a whole each time, so windows sharing it don't undo
 * each other's.
 */

import type { ConversationSettings } from "@/lib/agent-contract"
import { backendStorageKey } from "@/lib/backend-storage-key"

const KEY_PREFIX = "codeg:conversation-settings:"

export const MAX_CONVERSATIONS = 100

type Entry = [conversationId: number, settings: ConversationSettings]

function isOptionalText(value: unknown): boolean {
  return value === undefined || typeof value === "string"
}

function isEntry(value: unknown): value is Entry {
  if (!Array.isArray(value) || typeof value[0] !== "number") return false
  const settings: unknown = value[1]
  if (settings === null || typeof settings !== "object") return false
  const { mode, next_mode, options } = settings as Record<string, unknown>
  return (
    isOptionalText(mode) &&
    isOptionalText(next_mode) &&
    (options === undefined ||
      (options !== null &&
        typeof options === "object" &&
        Object.values(options).every((one) => typeof one === "string")))
  )
}

/** The latest first; a stored value nothing can read is none. */
function read(): Entry[] {
  try {
    const raw = localStorage.getItem(KEY_PREFIX + backendStorageKey())
    const value: unknown = raw ? JSON.parse(raw) : []
    return Array.isArray(value) ? value.filter(isEntry) : []
  } catch {
    return []
  }
}

export function rememberConversationSettings(
  conversationId: number,
  settings: ConversationSettings
): void {
  const entries = read()
  const [latest] = entries
  if (
    latest?.[0] === conversationId &&
    JSON.stringify(latest[1]) === JSON.stringify(settings)
  ) {
    return
  }
  const others = entries.filter(([id]) => id !== conversationId)
  const next: Entry[] = [[conversationId, settings], ...others]
  try {
    localStorage.setItem(
      KEY_PREFIX + backendStorageKey(),
      JSON.stringify(next.slice(0, MAX_CONVERSATIONS))
    )
  } catch {
    // Full, or not allowed: the backend's record still says it.
  }
}

export function getKnownConversationSettings(
  conversationId: number
): ConversationSettings | undefined {
  return read().find(([id]) => id === conversationId)?.[1]
}
