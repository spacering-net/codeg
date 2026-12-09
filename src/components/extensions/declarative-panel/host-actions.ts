/**
 * The actions Codeg adds to a json-render panel's own (`setState`, …), by
 * the names the SDK publishes (`@spacering-net/codeg-extension/spec`'s `HostAction`,
 * deltas D76), and the checks on their params. The params arrive resolved
 * (json-render has read `$state` / `$item` already) and come from the
 * extension: every one is checked here before it is used.
 */

/** `@spacering-net/codeg-extension/spec`'s `HostAction`, name for name. */
export const HOST_ACTION = {
  /** `{name, input?, resultPath?}`: the process's `panel/request`. */
  request: "codeg.request",
  /** `{conversationId}` */
  openConversation: "codeg.openConversation",
  /** `{folderId}` */
  openFolder: "codeg.openFolder",
  /** `{taskId}` */
  openTask: "codeg.openTask",
  /** `{text, conversationId?}`: fills a message box, never sends. */
  draftMessage: "codeg.draftMessage",
  /** `{url}`: the system browser. */
  openUrl: "codeg.openUrl",
  /** `{text}` */
  copy: "codeg.copy",
} as const

export type HostActionName = (typeof HOST_ACTION)[keyof typeof HOST_ACTION]

export const HOST_ACTION_NAMES: readonly HostActionName[] = [
  HOST_ACTION.request,
  HOST_ACTION.openConversation,
  HOST_ACTION.openFolder,
  HOST_ACTION.openTask,
  HOST_ACTION.draftMessage,
  HOST_ACTION.openUrl,
  HOST_ACTION.copy,
]

/**
 * A Codeg database id from a param: the SDK types ids as strings, and a
 * value read from state may be a number. `null` when it is not a positive
 * whole number.
 */
export function idParam(value: unknown): number | null {
  if (typeof value === "number") {
    return Number.isSafeInteger(value) && value > 0 ? value : null
  }
  if (typeof value !== "string") return null
  const text = value.trim()
  if (!/^\d+$/.test(text)) return null
  const id = Number(text)
  return Number.isSafeInteger(id) && id > 0 ? id : null
}

/** A text param: a string, or a number / boolean read from state as its
 *  text. `null` otherwise. */
export function textParam(value: unknown): string | null {
  if (typeof value === "string") return value
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value)
  }
  return null
}

/** Whether a param was given at all (`""` counts as not given). */
export function isGiven(value: unknown): boolean {
  return value !== undefined && value !== null && value !== ""
}

/** Where `codeg.openUrl` sends an address: the system browser for http(s),
 *  the OS handler for `mailto:` / `tel:`; anything else is not opened. */
export type UrlTarget =
  | { kind: "browser"; url: string }
  | { kind: "os"; url: string }

export function urlTarget(value: unknown): UrlTarget | null {
  if (typeof value !== "string") return null
  const text = value.trim()
  let parsed: URL
  try {
    parsed = new URL(text)
  } catch {
    return null
  }
  switch (parsed.protocol) {
    case "http:":
    case "https:":
      return { kind: "browser", url: parsed.href }
    case "mailto:":
    case "tel:":
      return { kind: "os", url: text }
    default:
      return null
  }
}

/**
 * The identity of one action with its params and the window context it
 * runs in, to drop a repeat while the first is still running (json-render
 * does not disable a button while its action runs). Keys are sorted so the
 * same params always match.
 */
export function actionKey(
  name: string,
  params: Record<string, unknown>,
  context: unknown
): string {
  try {
    return `${name}\u0000${JSON.stringify(
      [params, context],
      (_key, value: unknown) =>
        typeof value === "object" && value !== null && !Array.isArray(value)
          ? Object.fromEntries(
              Object.keys(value)
                .sort()
                .map((key) => [key, (value as Record<string, unknown>)[key]])
            )
          : value
    )}`
  } catch {
    // Not JSON (a cycle): one such action at a time.
    return name
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

const HOST_ACTION_SET: ReadonlySet<string> = new Set(HOST_ACTION_NAMES)

/** json-render's test for an `$item` expression (`isItemExpression`). */
function isItemRef(value: unknown): boolean {
  return isRecord(value) && typeof value.$item === "string"
}

/**
 * The binding with its top-level `{$item}` params made to resolve to the
 * item's value, when it is one of Codeg's actions; otherwise the binding as
 * it is. json-render 0.21 resolves a top-level `{$item}` action param to the
 * item's state path (`resolveActionParam`), which its own `setState` family
 * writes through; the SDK's host actions take values (`DynamicValue`). A
 * `$cond` that is always true resolves its `$then` as a prop is resolved:
 * to the value.
 */
function withItemValues(binding: unknown): unknown {
  if (!isRecord(binding)) return binding
  const { action, params } = binding
  if (typeof action !== "string" || !HOST_ACTION_SET.has(action)) {
    return binding
  }
  if (!isRecord(params)) return binding
  const keys = Object.keys(params)
  if (!keys.some((key) => isItemRef(params[key]))) return binding
  const resolved = Object.fromEntries(
    keys.map((key): [string, unknown] => {
      const value = params[key]
      return [
        key,
        isItemRef(value) ? { $cond: true, $then: value, $else: null } : value,
      ]
    })
  )
  return { ...binding, params: resolved }
}

/** An element's `on` / `watch` map with {@link withItemValues} applied. */
function bindingMapWithItemValues(map: unknown): unknown {
  if (!isRecord(map)) return map
  let changed = false
  const next = Object.fromEntries(
    Object.keys(map).map((event): [string, unknown] => {
      const bound = map[event]
      const rewritten = Array.isArray(bound)
        ? bound.map(withItemValues)
        : withItemValues(bound)
      if (
        Array.isArray(bound) && Array.isArray(rewritten)
          ? rewritten.some((entry, index) => entry !== bound[index])
          : rewritten !== bound
      ) {
        changed = true
      }
      return [event, rewritten]
    })
  )
  return changed ? next : map
}

/**
 * A spec's elements with Codeg's actions reading repeat items as values
 * (see {@link withItemValues}). Copies what it changes; the store's spec is
 * never written to.
 */
export function withHostItemValues(
  elements: Record<string, unknown>
): Record<string, unknown> {
  let changed = false
  const next = Object.fromEntries(
    Object.keys(elements).map((key): [string, unknown] => {
      const element = elements[key]
      if (!isRecord(element)) return [key, element]
      const on = bindingMapWithItemValues(element.on)
      const watch = bindingMapWithItemValues(element.watch)
      if (on === element.on && watch === element.watch) return [key, element]
      changed = true
      return [
        key,
        {
          ...element,
          ...(on === undefined ? {} : { on }),
          ...(watch === undefined ? {} : { watch }),
        },
      ]
    })
  )
  return changed ? next : elements
}
