/**
 * Which pairing links this page accepts (pure helpers).
 *
 * On SpaceRing every computer has its own page address,
 * `https://<hostId>.<region>.relay.codeg.app`, and everything this
 * browser keeps for that computer (device key, pairing, worker, push
 * subscription) lives under it. A link for another computer must not be
 * accepted there: it would replace the pairing, and that computer's App
 * would then run under this computer's address. A self-hosted relay has no
 * host id in its address and keeps one computer per address, replaced only
 * after the user confirms.
 */
import { supportedLocale, type Locale } from "../i18n/index.ts"
import { b64uEncode, utf8Encode } from "../proto/bytes.ts"
import { isHostId, normalizeOrigin } from "../proto/codec.ts"
import { isPairingFragment } from "../proto/pairing.ts"

/**
 * The host id the page's address names: its first DNS label when that is a
 * valid host id, else null (a self-hosted relay's address).
 */
export function pageHostId(hostname: string): string | null {
  const first = hostname.toLowerCase().split(".")[0]
  return isHostId(first) ? first : null
}

/** Whether a link for `hostId` may pair on the page at `hostname`. */
export function pageAcceptsHost(hostname: string, hostId: string): boolean {
  const named = pageHostId(hostname)
  return named === null || named === hostId
}

/**
 * `link` (a whole pairing link) as an address that opens the Codeg app. The
 * system opens an app only for the domains it was built with, and a relay may
 * be under any: `codeg.app/add` is one the app claims, and without the app it
 * is the page to get it from. The link travels in the fragment, so no server
 * sees it.
 */
export function codegAppLink(link: string): string {
  const json = JSON.stringify({ v: 2, link })
  return `https://codeg.app/add#d=${b64uEncode(utf8Encode(json))}`
}

export type PastedLink =
  /** `locale`: the language the link names (`?hl=`), if any. */
  | { ok: true; fragment: string; locale: Locale | null }
  | { ok: false; reason: "origin" | "bad_link" }

function normalized(origin: string): string | null {
  try {
    return normalizeOrigin(origin)
  } catch {
    return null
  }
}

/**
 * A pairing link the user pasted: only one for this page's own origin is
 * taken (its fragment is then checked like an opened link's). Another
 * origin's link would pair under the wrong address; it has to be opened
 * itself.
 */
export function pastedPairingFragment(
  text: string,
  pageOrigin: string
): PastedLink {
  const link = text.trim()
  const hash = link.indexOf("#")
  if (hash < 0) return { ok: false, reason: "bad_link" }
  // `https://<page>/?hl=<language>#pair=…`: the query is no part of the
  // origin.
  const head = link.slice(0, hash)
  const query = head.indexOf("?")
  const base = query < 0 ? head : head.slice(0, query)
  const origin = normalized(base)
  const page = normalized(pageOrigin) ?? pageOrigin
  if (origin === null || origin !== page) {
    return { ok: false, reason: "origin" }
  }
  const fragment = link.slice(hash)
  if (!isPairingFragment(fragment)) return { ok: false, reason: "bad_link" }
  const locale =
    query < 0
      ? null
      : supportedLocale(new URLSearchParams(head.slice(query)).get("hl"))
  return { ok: true, fragment, locale }
}
