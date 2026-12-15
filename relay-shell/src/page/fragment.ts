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
