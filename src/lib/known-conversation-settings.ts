"use client"

/**
 * Remembers what the conversations opened here were last set to, so one shows
 * its own settings the moment it is opened again: the backend's record of
 * them takes a round trip, on a phone's network a slow one. That record then
 * replaces it. Per agent: a conversation can go from one to another, whose
 * settings have the same ids and other values.
 *
 * One localStorage key per backend, holding the conversations opened last. It
 * is read and written as a whole each time, so windows sharing it don't undo
 * each other's.
 */

import type { ConversationSettings } from "@/lib/agent-contract"
import { backendStorageKey } from "@/lib/backend-storage-key"
import type { AgentType } from "@/lib/types"

const KEY_PREFIX = "codeg:conversation-settings:"

export const MAX_CONVERSATIONS = 100

type Entry = [
  conversationId: number,
  agent: AgentType,
  settings: ConversationSettings,
]

function isOptionalText(value: unknown): boolean {
  return value === undefined || typeof value === "string"
}

function isEntry(value: unknown): value is Entry {
  if (!Array.isArray(value) || typeof value[0] !== "number") return false
  if (typeof value[1] !== "string") return false
  const settings: unknown = value[2]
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
  agent: AgentType,
  settings: ConversationSettings
): void {
  const entries = read()
  const entry: Entry = [conversationId, agent, settings]
  if (JSON.stringify(entries[0]) === JSON.stringify(entry)) return
  const others = entries.filter(
    ([id, of]) => id !== conversationId || of !== agent
  )
  const next: Entry[] = [entry, ...others]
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
  conversationId: number,
  agent: AgentType
): ConversationSettings | undefined {
  return read().find(([id, of]) => id === conversationId && of === agent)?.[2]
}
