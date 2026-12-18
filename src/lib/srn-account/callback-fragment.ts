/**
 * SpaceRing's answer to a sign-in that returns to a web page: codeg-server
 * makes its login requests with the redirect `<origin>/srn-callback/`, and
 * SpaceRing sends the browser there with the code and state in the fragment
 * (which no server receives). On its own, with nothing to import, so that the
 * page's reading of it is tested alone.
 */

/** What `/srn-callback/` found in its fragment. */
export type SrnCallbackFragment =
  | { kind: "code"; code: string; state: string }
  /** `error=access_denied`. SpaceRing does not send a declined server
   *  sign-in back, but a page that says so is told apart all the same. */
  | { kind: "declined" }
  /** Nothing to finish: no fragment, or one that is not SpaceRing's answer. */
  | { kind: "invalid" }

/** A code or a state as SpaceRing and Codeg make them: 43–128 base64url
 *  characters. */
const OPAQUE = /^[A-Za-z0-9_-]{43,128}$/

/**
 * Reads SpaceRing's answer from `/srn-callback/`'s fragment
 * (`#code=…&state=…`): exactly a code and a state, each once and of the
 * shape SpaceRing makes, or `error=access_denied`. Anything else is
 * `invalid` and is not sent anywhere.
 */
export function parseSrnCallbackFragment(hash: string): SrnCallbackFragment {
  const raw = hash.startsWith("#") ? hash.slice(1) : hash
  if (!raw) return { kind: "invalid" }
  const params = new URLSearchParams(raw)
  const names = [...params.keys()]
  const once = (name: string): string | null =>
    params.getAll(name).length === 1 ? params.get(name) : null
  if (names.includes("error")) {
    const known = names.every((name) => name === "error" || name === "state")
    return known && once("error") === "access_denied"
      ? { kind: "declined" }
      : { kind: "invalid" }
  }
  const code = once("code")
  const state = once("state")
  const onlyThese = names.every((name) => name === "code" || name === "state")
  if (
    !onlyThese ||
    code === null ||
    state === null ||
    !OPAQUE.test(code) ||
    !OPAQUE.test(state)
  ) {
    return { kind: "invalid" }
  }
  return { kind: "code", code, state }
}
