import { isHostId } from "../proto/codec.ts"
import { isPairingFragment } from "../proto/pairing.ts"

/**
 * Reads a `#pair=…` fragment and removes it from the address at once: it
 * carries the pairing secret, which must not linger in the address bar, the
 * history entry or anything the user copies from there. Returns the
 * fragment (with its `#`), or null when there is none.
 */
export function takePairingFragment(
  loc: Pick<Location, "hash" | "pathname" | "search">,
  hist: Pick<History, "replaceState" | "state">
): string | null {
  const hash = loc.hash
  if (!isPairingFragment(hash)) return null
  hist.replaceState(hist.state, "", loc.pathname + loc.search)
  return hash
}

/** A conversation the worker asked to open (a notification was clicked). */
export interface OpenRequest {
  hostId: string
  conversationId: number
}

const OPEN_PREFIX = "#open="

/** Parses `#open=<hostId>:<conversationId>`; null when it is not one. */
export function parseOpenFragment(hash: string): OpenRequest | null {
  if (!hash.startsWith(OPEN_PREFIX)) return null
  const body = hash.slice(OPEN_PREFIX.length)
  const m = /^([a-z2-7]{26}):([1-9][0-9]*)$/.exec(body)
  if (!m || !isHostId(m[1])) return null
  const conversationId = Number(m[2])
  if (!Number.isSafeInteger(conversationId)) return null
  return { hostId: m[1], conversationId }
}

/**
 * Reads an `#open=…` fragment (the worker opens a new window with it when a
 * notification is clicked and no Shell page is open) and removes it from the
 * address, so a reload does not open the conversation again. A malformed
 * one is removed too.
 */
export function takeOpenFragment(
  loc: Pick<Location, "hash" | "pathname" | "search">,
  hist: Pick<History, "replaceState" | "state">
): OpenRequest | null {
  const hash = loc.hash
  if (!hash.startsWith(OPEN_PREFIX)) return null
  hist.replaceState(hist.state, "", loc.pathname + loc.search)
  return parseOpenFragment(hash)
}
