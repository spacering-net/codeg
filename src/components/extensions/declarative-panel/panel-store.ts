/**
 * The state store a json-render panel renders from, in json-render's
 * controlled mode (`StateProvider store={…}`: `initialState` and
 * `onStateChange` are then ignored and this is the only source).
 *
 * Everything the panel shows goes through it, checked:
 * - a spec the process sends (`load`): its shape, the property-path guard
 *   (`./guard`), the element cap, no child cycle, and the work budget
 *   (`./budget`) on the state it will be drawn with. A spec that fails is
 *   not drawn; the panel says why.
 * - the state the process sends (`load`; the backend sends the whole state
 *   after each patch): refused when it holds a `__proto__` key, then counted
 *   against the work budget with the spec it will be drawn with.
 * - every write from inside the panel — `$bindState` inputs, json-render's
 *   `setState` family, a request's `resultPath` (`set` / `update`): refused
 *   when its path passes through `__proto__`, `constructor` or `prototype`
 *   or its value holds a `__proto__` key, and when the state it makes would
 *   be over budget.
 *
 * A refused update leaves what is on screen as it was and raises a notice;
 * a refused spec shows the reason instead of the panel. The state is only
 * ever replaced as a whole (each committed snapshot is a new object), which
 * is what `useSyncExternalStore` and json-render's own change detection
 * (`===`) expect.
 *
 * Imports json-render: only the lazily loaded panel may import this.
 */

import {
  validateSpec,
  type Spec,
  type StateModel,
  type StateStore,
  type UIElement,
} from "@json-render/core"
import { createStoreAdapter } from "@json-render/core/store-utils"

import {
  MAX_PANEL_ELEMENTS,
  fitsWorkBudget,
} from "@/components/extensions/declarative-panel/budget"
import {
  findForbiddenKey,
  findForbiddenSpecPath,
  forbiddenSegmentOf,
  forbiddenWrite,
} from "@/components/extensions/declarative-panel/guard"
import type { PanelSpec } from "@/lib/extensions/types.gen"
import { hasChildCycle } from "@/lib/json-render/spec"

/** Why a panel is not drawn. */
export type PanelProblem =
  /** Not a spec json-render can draw; `element` names the element at
   *  fault when there is one, `detail` is json-render's own diagnosis. */
  | { kind: "invalid"; element: string | null; detail: string | null }
  /** A path or key that reaches an object's prototype, at `at`. */
  | { kind: "forbidden"; at: string }
  /** An element is its own descendant. */
  | { kind: "cycle" }
  /** More than `MAX_PANEL_ELEMENTS` elements. */
  | { kind: "tooManyElements" }
  /** Over the work budget with the state it would be drawn with. */
  | { kind: "overBudget" }

/** An update that was refused while the panel stays on screen. */
export type PanelNotice =
  | { kind: "forbidden"; at: string }
  | { kind: "overBudget" }

export interface PanelStatus {
  /** The spec to draw, checked; `null` while there is none or it was
   *  refused (then `problem` says why). */
  spec: Spec | null
  problem: PanelProblem | null
  notice: PanelNotice | null
}

/** The panel's state as the store holds it (`PanelView.state`). */
export type PanelState = { [k: string]: unknown } | null | undefined

export interface PanelStore extends StateStore {
  /** Take the process's current spec and state (the store's `PanelView`).
   *  The same pair again is a no-op. */
  load(spec: PanelSpec | null | undefined, state: PanelState): void
  getStatus(): PanelStatus
  subscribeStatus(listener: () => void): () => void
  dismissNotice(): void
}

/** The checked spec, or why it cannot be drawn. */
export type PreparedSpec =
  | { kind: "none" }
  | { kind: "ok"; spec: Spec }
  | { kind: "problem"; problem: PanelProblem }

/** json-render's structural findings a spec is refused for: the renderer
 *  would draw nothing, or (a repeat without children) the v2.2 rule. Its
 *  other findings (a `visible` written into `props`, say) are mistakes
 *  json-render draws around, and are left to it. */
const REFUSED_ISSUES: ReadonlySet<string> = new Set([
  "missing_root",
  "root_not_found",
  "empty_spec",
  "missing_child",
  "repeat_without_children",
])

const hasOwn = (object: object, key: string): boolean =>
  Object.prototype.hasOwnProperty.call(object, key)

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function isKeyList(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((key) => typeof key === "string")
}

function isRepeat(value: unknown): boolean {
  if (!isRecord(value)) return false
  const { statePath, key } = value
  const pathOk =
    typeof statePath === "string" ||
    (isRecord(statePath) && typeof statePath.$item === "string")
  return pathOk && (key === undefined || typeof key === "string")
}

function invalid(element: string | null, detail: string | null = null) {
  return {
    kind: "problem",
    problem: { kind: "invalid", element, detail },
  } as const
}

/** The element at fault when the elements are not shaped the way
 *  json-render reads them (the root's key when it is missing), or `null`. */
function misshapenElement(
  root: string,
  elements: Record<string, unknown>
): string | null {
  for (const key of Object.keys(elements)) {
    const element = elements[key]
    if (!isRecord(element) || typeof element.type !== "string") return key
    if (element.props != null && !isRecord(element.props)) return key
    if (element.children !== undefined && !isKeyList(element.children)) {
      return key
    }
    if (element.slots !== undefined) {
      if (!isRecord(element.slots)) return key
      if (!Object.values(element.slots).every(isKeyList)) return key
    }
    if (element.repeat !== undefined && !isRepeat(element.repeat)) return key
    if (element.on !== undefined && !isRecord(element.on)) return key
    if (element.watch !== undefined && !isRecord(element.watch)) return key
    // Only own keys are elements: `spec.elements[key]` would find
    // `Object.prototype`'s members too.
    const named = [
      ...(isKeyList(element.children) ? element.children : []),
      ...(isRecord(element.slots)
        ? Object.values(element.slots).flatMap((slot) =>
            isKeyList(slot) ? slot : []
          )
        : []),
    ]
    if (named.some((child) => !hasOwn(elements, child))) return key
  }
  return hasOwn(elements, root) ? null : root
}

/** Check a spec before anything draws it (everything but the budget, which
 *  depends on the state). */
export function prepareSpec(raw: PanelSpec | null | undefined): PreparedSpec {
  if (raw === null || raw === undefined) return { kind: "none" }
  if (!isRecord(raw)) return invalid(null)

  const forbiddenKey = findForbiddenKey(raw)
  if (forbiddenKey !== null) {
    return { kind: "problem", problem: { kind: "forbidden", at: forbiddenKey } }
  }

  const { root, elements, state } = raw
  if (typeof root !== "string" || root === "" || !isRecord(elements)) {
    return invalid(null)
  }
  if (state !== undefined && state !== null && !isRecord(state)) {
    return invalid(null)
  }
  if (Object.keys(elements).length > MAX_PANEL_ELEMENTS) {
    return { kind: "problem", problem: { kind: "tooManyElements" } }
  }
  const misshapen = misshapenElement(root, elements)
  if (misshapen !== null) return invalid(misshapen)

  const forbiddenPath = findForbiddenSpecPath(raw)
  if (forbiddenPath !== null) {
    return {
      kind: "problem",
      problem: { kind: "forbidden", at: forbiddenPath },
    }
  }

  // The shape is checked above: the elements are json-render's.
  const shaped = elements as Record<string, UIElement>
  const spec: Spec = isRecord(state)
    ? { root, elements: shaped, state }
    : { root, elements: shaped }

  if (hasChildCycle(spec)) {
    return { kind: "problem", problem: { kind: "cycle" } }
  }
  // Without the state: json-render would hold the spec's initial state
  // against its repeats, and a panel's state comes from the process.
  const { issues } = validateSpec({ root, elements: shaped })
  const refused = issues.find(
    (issue) => issue.severity === "error" && REFUSED_ISSUES.has(issue.code)
  )
  if (refused) return invalid(refused.elementKey ?? null, refused.message)

  return { kind: "ok", spec }
}

/** The panel's store, loaded with the spec and state it opens with. */
export function createPanelStore(
  spec: PanelSpec | null | undefined,
  state: PanelState
): PanelStore {
  let snapshot: StateModel = {}
  let status: PanelStatus = { spec: null, problem: null, notice: null }
  let prepared: PreparedSpec = { kind: "none" }
  let loaded = false
  let lastSpec: PanelSpec | null | undefined
  let lastState: PanelState
  const stateListeners = new Set<() => void>()
  const statusListeners = new Set<() => void>()

  const emit = (listeners: Set<() => void>) => {
    for (const listener of [...listeners]) listener()
  }

  const setStatus = (next: PanelStatus) => {
    if (
      next.spec === status.spec &&
      next.problem === status.problem &&
      next.notice === status.notice
    ) {
      return
    }
    status = next
    emit(statusListeners)
  }

  const commit = (next: StateModel) => {
    if (next === snapshot) return
    snapshot = next
    emit(stateListeners)
  }

  const refuse = (notice: PanelNotice) => {
    console.warn("[Extensions] panel update refused:", notice)
    setStatus({ ...status, notice })
  }

  // json-render's own `set` / `update` (unchanged-value detection, immutable
  // writes) over the snapshot held here; every write lands in
  // `setSnapshot`, which counts it before it is committed.
  const adapter = createStoreAdapter({
    getSnapshot: () => snapshot,
    setSnapshot: (next) => {
      if (status.spec !== null && !fitsWorkBudget(status.spec, next)) {
        refuse({ kind: "overBudget" })
        return
      }
      commit(next)
    },
    subscribe: (listener) => {
      stateListeners.add(listener)
      return () => {
        stateListeners.delete(listener)
      }
    },
  })

  const load = (
    rawSpec: PanelSpec | null | undefined,
    rawState: PanelState
  ): void => {
    if (loaded && rawSpec === lastSpec && rawState === lastState) return
    const specChanged = !loaded || rawSpec !== lastSpec
    loaded = true
    lastSpec = rawSpec
    lastState = rawState
    if (specChanged) prepared = prepareSpec(rawSpec)

    if (prepared.kind === "problem") {
      setStatus({ spec: null, problem: prepared.problem, notice: null })
      return
    }
    const next = prepared.kind === "ok" ? prepared.spec : null

    // The backend's current state; before it has one, the spec's initial
    // state.
    let candidate: StateModel = isRecord(rawState)
      ? rawState
      : (next?.state ?? {})
    let notice: PanelNotice | null = null
    const forbidden = findForbiddenKey(candidate)
    if (forbidden !== null) {
      console.warn("[Extensions] panel state refused at", forbidden)
      notice = { kind: "forbidden", at: forbidden }
      candidate = snapshot
    }

    if (next === null) {
      commit(candidate)
      setStatus({ spec: null, problem: null, notice })
      return
    }
    if (!fitsWorkBudget(next, candidate)) {
      // The same spec on screen keeps its last good state; a new spec over
      // budget is not drawn at all.
      if (!specChanged && status.spec !== null) {
        refuse({ kind: "overBudget" })
      } else {
        setStatus({ spec: null, problem: { kind: "overBudget" }, notice: null })
      }
      return
    }
    commit(candidate)
    setStatus({ spec: next, problem: null, notice })
  }

  const store: PanelStore = {
    get: (path) =>
      forbiddenSegmentOf(path) === null ? adapter.get(path) : undefined,
    set: (path, value) => {
      const refused = forbiddenWrite(path, value)
      if (refused !== null) {
        refuse({ kind: "forbidden", at: refused })
        return
      }
      adapter.set(path, value)
    },
    update: (updates) => {
      for (const path of Object.keys(updates)) {
        const refused = forbiddenWrite(path, updates[path])
        if (refused !== null) {
          refuse({ kind: "forbidden", at: refused })
          return
        }
      }
      adapter.update(updates)
    },
    getSnapshot: () => snapshot,
    getServerSnapshot: () => snapshot,
    subscribe: adapter.subscribe,
    load,
    getStatus: () => status,
    subscribeStatus: (listener) => {
      statusListeners.add(listener)
      return () => {
        statusListeners.delete(listener)
      }
    },
    dismissNotice: () => {
      if (status.notice !== null) setStatus({ ...status, notice: null })
    },
  }

  load(spec, state)
  return store
}
