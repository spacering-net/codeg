/**
 * The property-path guard of a json-render panel (plan §8.3, deltas D45).
 *
 * json-render 0.21 reads and writes state with plain property access, so a
 * path through `__proto__`, `constructor` or `prototype` reaches an object's
 * prototype — `Object.prototype` of the whole window, on a write. A value
 * with its own `__proto__` key (what `JSON.parse` makes of one) is refused
 * too. The criteria are the contract crate's (`contrib.rs`:
 * `FORBIDDEN_POINTER_TOKENS`, `FORBIDDEN_VALUE_KEY`, `find_forbidden_key`),
 * which the backend applies to what a process posts; the panel applies them
 * again where the browser is the one writing.
 *
 * Pure and free of json-render, so it costs the main bundle nothing.
 */

/** Path segments that walk into an object's prototype chain. */
export const FORBIDDEN_POINTER_TOKENS: ReadonlySet<string> = new Set([
  "__proto__",
  "constructor",
  "prototype",
])

/** The object key that sets an object's prototype when assigned. */
export const FORBIDDEN_VALUE_KEY = "__proto__"

const hasOwn = (object: object, key: string): boolean =>
  Object.prototype.hasOwnProperty.call(object, key)

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/**
 * A state path's segments exactly as json-render splits them
 * (`parseJsonPointer`): a leading `/` is dropped, a path without one is split
 * all the same, and `~1` / `~0` are decoded.
 */
export function pointerSegments(path: string): string[] {
  const raw = path.startsWith("/") ? path.slice(1).split("/") : path.split("/")
  return raw.map((token) => token.replace(/~1/g, "/").replace(/~0/g, "~"))
}

/** The first forbidden segment of a state path, or `null`. */
export function forbiddenSegmentOf(path: string): string | null {
  for (const segment of pointerSegments(path)) {
    if (FORBIDDEN_POINTER_TOKENS.has(segment)) return segment
  }
  return null
}

function escapeToken(token: string): string {
  return token.replace(/~/g, "~0").replace(/\//g, "~1")
}

/**
 * Where `value` holds its own `__proto__` key, as a JSON Pointer from
 * `value` (`/rows/1/__proto__`), or `null`. Iterative: a deep value cannot
 * overflow the stack; a value met twice is looked at once.
 */
export function findForbiddenKey(value: unknown): string | null {
  const seen = new Set<object>()
  const stack: { value: unknown; at: string }[] = [{ value, at: "" }]
  while (stack.length > 0) {
    const frame = stack.pop()
    if (!frame) break
    const current = frame.value
    if (typeof current !== "object" || current === null) continue
    if (seen.has(current)) continue
    seen.add(current)
    if (Array.isArray(current)) {
      current.forEach((item, index) => {
        stack.push({ value: item, at: `${frame.at}/${index}` })
      })
      continue
    }
    if (hasOwn(current, FORBIDDEN_VALUE_KEY)) {
      return `${frame.at}/${FORBIDDEN_VALUE_KEY}`
    }
    for (const key of Object.keys(current)) {
      stack.push({
        value: (current as Record<string, unknown>)[key],
        at: `${frame.at}/${escapeToken(key)}`,
      })
    }
  }
  return null
}

/**
 * Why a write of `value` at `path` is refused — the path, or where the value
 * holds a `__proto__` key — or `null` when it may go ahead.
 */
export function forbiddenWrite(path: string, value: unknown): string | null {
  if (forbiddenSegmentOf(path) !== null) return path
  const inValue = findForbiddenKey(value)
  return inValue === null ? null : `${path}${inValue}`
}

/** Keys whose string value is a state path in a spec: reads (`$state`,
 *  `$item`), two-way bindings (`$bindState`, `$bindItem`), repeats and the
 *  built-in state actions' params (`statePath`, `clearStatePath`). */
const PATH_KEYS: ReadonlySet<string> = new Set([
  "$state",
  "$bindState",
  "$bindItem",
  "$item",
  "statePath",
  "clearStatePath",
])

/** Keys whose object's own keys are state paths: an element's `watch`, an
 *  action's `onSuccess.set` / `onError.set`. */
const PATH_MAP_KEYS: ReadonlySet<string> = new Set(["watch", "set"])

/**
 * The first state path written into a spec that passes through a forbidden
 * segment, or `null`. Paths computed while the panel runs (a `$state` read
 * into an action's `statePath`, say) are caught where they are written: the
 * panel's store.
 */
export function findForbiddenSpecPath(spec: unknown): string | null {
  const seen = new Set<object>()
  const stack: unknown[] = [spec]
  while (stack.length > 0) {
    const current = stack.pop()
    if (typeof current !== "object" || current === null) continue
    if (seen.has(current)) continue
    seen.add(current)
    if (Array.isArray(current)) {
      for (const item of current) stack.push(item)
      continue
    }
    for (const key of Object.keys(current)) {
      const child = (current as Record<string, unknown>)[key]
      if (PATH_KEYS.has(key) && typeof child === "string") {
        if (forbiddenSegmentOf(child) !== null) return child
      }
      if (PATH_MAP_KEYS.has(key) && isRecord(child)) {
        for (const path of Object.keys(child)) {
          if (forbiddenSegmentOf(path) !== null) return path
        }
      }
      stack.push(child)
    }
  }
  return null
}
