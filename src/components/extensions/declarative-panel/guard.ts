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
      // Every own property, not only the indices: a write through a
      // segment such as `-1` puts an object on an array beside them.
      for (const key of Object.keys(current)) {
        stack.push({
          value: (current as unknown as Record<string, unknown>)[key],
          at: `${frame.at}/${escapeToken(key)}`,
        })
      }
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
 * What makes a state value unfit to hold, or `null`: where it has its own
 * `__proto__` key (a pointer from the value), or a forbidden path an
 * expression-shaped object in it names. json-render resolves an action's
 * params twice — once in the element's scope, then `resolveAction` reads
 * any `{$state}` object among the results again — so data read from the
 * state can turn into a path lookup.
 */
export function findForbiddenValue(value: unknown): string | null {
  return findForbiddenKey(value) ?? findForbiddenExpressionPath(value)
}

/**
 * The top-level state key Codeg keeps for itself: `/codeg/context` is the
 * window's folder and conversation (`PanelContext`), read-only to the
 * panel. A path write into it is refused; a whole state from elsewhere (a
 * spec's initial one, the process's, a request's result at `""`) has its
 * `codeg` key replaced by Codeg's.
 */
export const RESERVED_STATE_KEY = "codeg"

/** Whether a state path is in Codeg's own part of the state (`/codeg`,
 *  `/codeg/…`). */
export function isReservedPath(path: string): boolean {
  return pointerSegments(path)[0] === RESERVED_STATE_KEY
}

/**
 * Why a write of `value` at `path` is refused — the path, or what is wrong
 * with the value ({@link findForbiddenValue}) — or `null` when it may go
 * ahead.
 */
export function forbiddenWrite(path: string, value: unknown): string | null {
  if (forbiddenSegmentOf(path) !== null) return path
  const inKey = findForbiddenKey(value)
  if (inKey !== null) return `${path}${inKey}`
  return findForbiddenExpressionPath(value)
}

/** Expression keys whose string value is a state path, wherever json-render
 *  resolves expressions in an element (props, `visible`, `repeat`, action
 *  params): reads (`$state`, `$item`) and two-way bindings (`$bindState`,
 *  `$bindItem`). */
const EXPRESSION_PATH_KEYS: readonly string[] = [
  "$state",
  "$bindState",
  "$bindItem",
  "$item",
]

/** Action params that name a state path: json-render's built-in state
 *  actions (`statePath`, `clearStatePath`) and `codeg.request`'s
 *  `resultPath`. */
const BINDING_PATH_PARAMS: readonly string[] = [
  "statePath",
  "clearStatePath",
  "resultPath",
]

/** The paths a `$template` string (or a confirmation's title and message,
 *  which json-render interpolates the same way) reads: `${/path}`. */
function templatePaths(template: string): string[] {
  const paths: string[] = []
  for (const match of template.matchAll(/\$\{([^}]+)\}/g)) paths.push(match[1])
  return paths
}

function firstForbidden(paths: Iterable<string>): string | null {
  for (const path of paths) {
    if (forbiddenSegmentOf(path) !== null) return path
  }
  return null
}

/** The first forbidden path an expression anywhere inside `value` names. */
export function findForbiddenExpressionPath(value: unknown): string | null {
  const seen = new Set<object>()
  const stack: unknown[] = [value]
  while (stack.length > 0) {
    const current = stack.pop()
    if (typeof current !== "object" || current === null) continue
    if (seen.has(current)) continue
    seen.add(current)
    if (Array.isArray(current)) {
      // Every own property, not only the indices (see `findForbiddenKey`).
      for (const key of Object.keys(current)) {
        stack.push((current as unknown as Record<string, unknown>)[key])
      }
      continue
    }
    const record = current as Record<string, unknown>
    for (const key of EXPRESSION_PATH_KEYS) {
      const path = hasOwn(record, key) ? record[key] : undefined
      if (typeof path === "string" && forbiddenSegmentOf(path) !== null) {
        return path
      }
    }
    const template = hasOwn(record, "$template") ? record.$template : undefined
    if (typeof template === "string") {
      const found = firstForbidden(templatePaths(template))
      if (found !== null) return found
    }
    for (const key of Object.keys(record)) stack.push(record[key])
  }
  return null
}

/** The first forbidden path an action binding (or a list of them, with
 *  their `onSuccess` / `onError` follow-ups) writes or reads. */
function forbiddenBindingPath(bindings: unknown): string | null {
  const seen = new Set<object>()
  const stack: unknown[] = [bindings]
  while (stack.length > 0) {
    const current = stack.pop()
    if (typeof current !== "object" || current === null) continue
    if (seen.has(current)) continue
    seen.add(current)
    if (Array.isArray(current)) {
      for (const item of current) stack.push(item)
      continue
    }
    const binding = current as Record<string, unknown>
    const params = binding.params
    if (isRecord(params)) {
      for (const key of BINDING_PATH_PARAMS) {
        const path = hasOwn(params, key) ? params[key] : undefined
        if (typeof path === "string" && forbiddenSegmentOf(path) !== null) {
          return path
        }
      }
    }
    if (isRecord(binding.confirm)) {
      for (const text of [binding.confirm.title, binding.confirm.message]) {
        if (typeof text !== "string") continue
        const found = firstForbidden(templatePaths(text))
        if (found !== null) return found
      }
    }
    for (const key of ["onSuccess", "onError"]) {
      const next = hasOwn(binding, key) ? binding[key] : undefined
      if (!isRecord(next)) continue
      if (isRecord(next.set)) {
        const found = firstForbidden(Object.keys(next.set))
        if (found !== null) return found
      }
      // `{action, params}`: a follow-up binding.
      stack.push(next)
    }
  }
  return null
}

/**
 * The first state path written into a spec's elements that passes through a
 * forbidden segment, or `null`. Only the places json-render (and Codeg's
 * actions) read as paths count; the spec's initial `state` is data, held
 * only to the `__proto__` key check. Paths computed while the panel runs (a
 * `$state` read into an action's `statePath`, say) are caught where they
 * are written: the panel's store.
 */
export function findForbiddenSpecPath(
  elements: Record<string, unknown>
): string | null {
  for (const key of Object.keys(elements)) {
    const element = elements[key]
    if (!isRecord(element)) continue
    // Props, `visible`, `repeat`'s `$item` and action params all resolve
    // expressions.
    const inExpression = findForbiddenExpressionPath(element)
    if (inExpression !== null) return inExpression
    if (isRecord(element.repeat)) {
      const { statePath } = element.repeat
      if (
        typeof statePath === "string" &&
        forbiddenSegmentOf(statePath) !== null
      ) {
        return statePath
      }
    }
    if (isRecord(element.on)) {
      const found = forbiddenBindingPath(Object.values(element.on))
      if (found !== null) return found
    }
    if (isRecord(element.watch)) {
      const watched = firstForbidden(Object.keys(element.watch))
      if (watched !== null) return watched
      const found = forbiddenBindingPath(Object.values(element.watch))
      if (found !== null) return found
    }
  }
  return null
}
