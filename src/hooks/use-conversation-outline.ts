"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import type { AdapterMessageText } from "@/lib/adapters/ai-elements-adapter"
import {
  earlierTurnsOf,
  type EarlierTurns,
} from "@/lib/adapters/timeline-turns"
import type { OlderCursor } from "@/lib/agent-contract"
import { getConversationTranscriptOutline } from "@/lib/api/history-transcript"
import {
  getTranscriptOutline,
  isStaleTranscriptCursor,
} from "@/lib/api/transcript"
import { warmTurnFileChanges } from "@/lib/session-files"

export type ConversationOutlineState =
  /** Nothing to outline: disabled, or no turns above the window. */
  | { status: "idle" }
  | { status: "loading" }
  | { status: "error" }
  /** `earlier` is exactly the history above the window. */
  | { status: "ready"; earlier: EarlierTurns }

export interface ConversationOutlineRequest {
  /** The live connection the window follows; null for a history one. */
  connectionId: string | null
  /** DB row id to read history with; null while the conversation has none. */
  rowId: number | null
  /** The snapshot the window was loaded from (`ClientTranscript.loaded`). */
  loaded: object | null
  /** Where the window starts. */
  older: OlderCursor | null
  enabled: boolean
  text: AdapterMessageText
  /** The window's cursor is stale: the turns above it changed, so the
   *  transcript has to be loaded again. */
  onStale: () => void
}

interface FetchedOutline {
  loaded: object | null
  /** The window it was fetched for. */
  key: string
  source: string
  before: number
  earlier: EarlierTurns
}

const IDLE: ConversationOutlineState = { status: "idle" }
const LOADING: ConversationOutlineState = { status: "loading" }
const ERROR: ConversationOutlineState = { status: "error" }

/** What of `earlier` lies above a window starting at turn `before`. */
function above(earlier: EarlierTurns, before: number): EarlierTurns {
  const { turns, turnIndexById } = earlier
  const end = turns.findIndex(
    (turn) => (turnIndexById.get(turn.id) ?? 0) >= before
  )
  return end < 0 ? earlier : { turns: turns.slice(0, end), turnIndexById }
}

/**
 * The message navigator's outline of the history above a conversation's
 * loaded window, read from where the window came from — the live connection
 * or the history — while `enabled` (the navigator is open and there are
 * messages above the window), and reused for as long as it still covers it.
 *
 * An outline fetched for a window keeps serving it as older pages are
 * prepended (the window only grows upwards within one loaded snapshot). A
 * snapshot loaded again — after a reset, a rewind, a switch to another source
 * — takes a fetch of its own unless it starts at the very same cursor, which
 * names the same turns. One fetch at a time; a window whose fetch failed is
 * not fetched again until it moves or `retry`, and one the backend calls
 * stale asks for the transcript to be reloaded. A fetched outline stays
 * loading while its edits are parsed, a slice at a time
 * (`warmTurnFileChanges`).
 */
export function useConversationOutline({
  connectionId,
  rowId,
  loaded,
  older,
  enabled,
  text,
  onStale,
}: ConversationOutlineRequest): {
  state: ConversationOutlineState
  retry: () => void
} {
  const [fetched, setFetched] = useState<FetchedOutline | null>(null)
  const [failedKey, setFailedKey] = useState<string | null>(null)
  const inFlight = useRef(false)

  const source =
    connectionId != null
      ? `live:${connectionId}`
      : rowId != null
        ? `row:${rowId}`
        : null
  const before = older?.before ?? 0
  const key =
    enabled && source != null && older != null
      ? `${source}:${older.before}:${older.prefix_hash}`
      : null

  const earlier = useMemo(() => {
    if (key == null || fetched == null || fetched.source !== source) return null
    if (fetched.key === key) return fetched.earlier
    return fetched.loaded === loaded && before <= fetched.before
      ? above(fetched.earlier, before)
      : null
  }, [key, fetched, source, loaded, before])

  // The window now, for a fetch that lands after it moved on.
  const latest = useRef({ key, text, onStale })
  useEffect(() => {
    latest.current = { key, text, onStale }
  }, [key, text, onStale])

  useEffect(() => {
    if (key == null || source == null || older == null) return
    if (earlier != null || failedKey === key || inFlight.current) return
    const read =
      connectionId != null
        ? getTranscriptOutline(connectionId, older)
        : rowId != null
          ? getConversationTranscriptOutline(rowId, older)
          : null
    if (read == null) return
    inFlight.current = true
    read
      .then((outline) => {
        const landed = earlierTurnsOf(outline, latest.current.text)
        // Its edits are parsed before it is served, between frames: the
        // navigator would otherwise parse the whole history in one render.
        warmTurnFileChanges(landed.turns, () => {
          inFlight.current = false
          setFetched({
            loaded,
            key,
            source,
            before: older.before,
            earlier: landed,
          })
        })
      })
      .catch((error: unknown) => {
        inFlight.current = false
        setFailedKey(key)
        if (latest.current.key === key && isStaleTranscriptCursor(error)) {
          latest.current.onStale()
        }
      })
    // `fetched` and `failedKey` re-run this after every landing: an outline
    // fetched for a window that has moved on since may not cover the current
    // one, which then needs its own fetch.
  }, [
    key,
    source,
    connectionId,
    rowId,
    loaded,
    older,
    earlier,
    failedKey,
    fetched,
  ])

  const retry = useCallback(() => setFailedKey(null), [])

  const state = useMemo<ConversationOutlineState>(() => {
    if (key == null) return IDLE
    if (earlier != null) return { status: "ready", earlier }
    return failedKey === key ? ERROR : LOADING
  }, [key, earlier, failedKey])

  return { state, retry }
}
