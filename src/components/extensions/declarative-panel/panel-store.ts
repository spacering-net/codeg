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
 *   against the work budget with the spec it will be drawn with. The first
 *   one is the panel's state; after that only what changed between the
 *   process's previous state and this one is written into the panel's
 *   (`mergeProcessState`): a `ui/panelPost` is a patch, so the panel's own
 *   writes (`$bindState`, a request's `resultPath`) stay unless the process
 *   writes the same place. A push of only a new spec keeps the state the
 *   panel has.
 * - every write from inside the panel — `$bindState` inputs, json-render's
 *   `setState` family, a request's `resultPath` (`set` / `update` /
 *   `replace`): refused
 *   when its path passes through `__proto__`, `constructor` or `prototype`
 *   or its value holds a `__proto__` key, and when the state it makes would
 *   be over budget — counted after every single write of a batch, so no
 *   write ever works on a state the budget has not passed; and when it
 *   goes into `/codeg`, Codeg's own part (`RESERVED_STATE_KEY`).
 *
 * `/codeg/context` is the window's folder and conversation as the panel
 * was last given them (`setContext`), absent until then. Every state the
 * store commits carries Codeg's `codeg` object, whatever a whole state
 * from the process, the spec or a request said under that key.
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
  getByPath,
  type Spec,
  type StateModel,
  type StateStore,
  type UIElement,
} from "@json-render/core"
import { immutableSetByPath } from "@json-render/core/store-utils"

import {
  MAX_PANEL_ELEMENTS,
  fitsWorkBudget,
} from "@/components/extensions/declarative-panel/budget"
import {
  findForbiddenExpressionPath,
  findForbiddenKey,
  findForbiddenSpecPath,
  findForbiddenValue,
  forbiddenSegmentOf,
  forbiddenWrite,
  isReservedPath,
  RESERVED_STATE_KEY,
} from "@/components/extensions/declarative-panel/guard"
import { withHostItemValues } from "@/components/extensions/declarative-panel/host-actions"
import type { PanelContext, PanelSpec } from "@/lib/extensions/types.gen"
import { hasChildCycle } from "@/lib/json-render/spec"

/** Why a panel is not drawn. */
export type PanelProblem =
  /** Not a spec json-render can draw; `element` names the element at
   *  fault when there is one. */
  | { kind: "invalid"; element: string | null }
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
  /** `set`, answering whether the write was taken (a refused one raises
   *  the notice). */
  trySet(path: string, value: unknown): boolean
  /** Replace the whole state (a request's `resultPath` of `""`), checked
   *  like any write. Answers whether it was taken. */
  replace(next: Record<string, unknown>): boolean
  /** Put the window's context at `/codeg/context`, as a new object. */
  setContext(context: PanelContext | null): void
  getStatus(): PanelStatus
  /** How many times a load brought a state that was taken (the process's
   *  state, or a spec's initial one) — even one equal to what the panel
   *  held. A spec alone that keeps the state does not count, nor does a
   *  process state equal by value to the one last taken. */
  stateLoads(): number
  subscribeStatus(listener: () => void): () => void
  dismissNotice(): void
}

/** The checked spec, or why it cannot be drawn. */
export type PreparedSpec =
  | { kind: "none" }
  | { kind: "ok"; spec: Spec }
  | { kind: "problem"; problem: PanelProblem }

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

function invalid(element: string | null): PreparedSpec {
  return { kind: "problem", problem: { kind: "invalid", element } }
}

/**
 * The element at fault when the elements are not shaped the way json-render
 * reads them — a malformed field, a child that is not there, a repeat with
 * nothing to repeat (json-render's `repeat_without_children`) — or the
 * root's key when it is missing; `null` when they are fine. One pass over
 * the elements: json-render's own `validateSpec` also walks every repeat
 * path context, which a small graph sharing descendants between relative
 * repeats can make exponential.
 */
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
    if (element.repeat !== undefined) {
      if (!isRepeat(element.repeat)) return key
      if (!isKeyList(element.children) || element.children.length === 0) {
        return key
      }
    }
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

  const root = raw.root
  const elements = raw.elements
  const state = raw.state
  if (typeof root !== "string" || root === "" || !isRecord(elements)) {
    return invalid(null)
  }
  if (state !== undefined && state !== null && !isRecord(state)) {
    return invalid(null)
  }
  // The initial state is data, but data an action's params can read as a
  // `{$state}` lookup (`findForbiddenValue`).
  const inState = findForbiddenValue(state)
  if (inState !== null) {
    return { kind: "problem", problem: { kind: "forbidden", at: inState } }
  }
  if (Object.keys(elements).length > MAX_PANEL_ELEMENTS) {
    return { kind: "problem", problem: { kind: "tooManyElements" } }
  }
  const misshapen = misshapenElement(root, elements)
  if (misshapen !== null) return invalid(misshapen)

  const forbiddenPath = findForbiddenSpecPath(elements)
  if (forbiddenPath !== null) {
    return {
      kind: "problem",
      problem: { kind: "forbidden", at: forbiddenPath },
    }
  }

  // The shape is checked above: the elements are json-render's.
  const shaped = withHostItemValues(elements) as Record<string, UIElement>
  const spec: Spec = isRecord(state)
    ? { root, elements: shaped, state }
    : { root, elements: shaped }

  if (hasChildCycle(spec)) {
    return { kind: "problem", problem: { kind: "cycle" } }
  }
  return { kind: "ok", spec }
}

/** Whether two JSON values are equal (objects by their own keys, in any
 *  order; arrays element by element). */
function jsonEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (Array.isArray(a)) {
    return (
      Array.isArray(b) &&
      a.length === b.length &&
      a.every((item, index) => jsonEqual(item, b[index]))
    )
  }
  if (isRecord(a)) {
    if (!isRecord(b)) return false
    const keys = Object.keys(a)
    return (
      keys.length === Object.keys(b).length &&
      keys.every((key) => hasOwn(b, key) && jsonEqual(a[key], b[key]))
    )
  }
  return false
}

/** `current` with what changed from `before` to `after` written into it;
 *  `current` itself when nothing did. See {@link mergeProcessState}. */
function mergeValue(
  current: unknown,
  before: unknown,
  after: unknown
): unknown {
  if (before === after) return current
  if (isRecord(before) && isRecord(after)) {
    // The panel replaced the object with something else: it stays unless
    // the process changed something under it, which then wins, as the
    // process's object.
    if (!isRecord(current)) return jsonEqual(before, after) ? current : after
    return mergeRecord(current, before, after)
  }
  return jsonEqual(before, after) ? current : after
}

function mergeRecord(
  current: Record<string, unknown>,
  before: Record<string, unknown>,
  after: Record<string, unknown>
): Record<string, unknown> {
  let result: Record<string, unknown> | null = null
  const put = (key: string, value: unknown) => {
    const target = (result ??= { ...current })
    // `defineProperty`, not assignment: a key named `__proto__` (refused
    // before this runs) would otherwise set the object's prototype.
    Object.defineProperty(target, key, {
      value,
      enumerable: true,
      writable: true,
      configurable: true,
    })
  }
  for (const key of Object.keys(after)) {
    if (!hasOwn(before, key)) {
      // The process added it: written, unless the panel has the same.
      if (!(hasOwn(current, key) && jsonEqual(current[key], after[key]))) {
        put(key, after[key])
      }
      continue
    }
    const merged = mergeValue(current[key], before[key], after[key])
    if (merged !== current[key]) put(key, merged)
  }
  for (const key of Object.keys(before)) {
    if (hasOwn(after, key) || !hasOwn(current, key)) continue
    // The process removed it.
    const target = (result ??= { ...current })
    delete target[key]
  }
  return result ?? current
}

/**
 * The panel's state after the process's state went from `before` to
 * `after`: only the places that changed between the two are written into
 * `current` (added, replaced, or removed; an array is one value). The
 * backend sends its whole state after each `ui/panelPost`, and a post's
 * state is a patch: places the process did not touch keep what the panel
 * wrote there. `current` itself when nothing changed; never mutated.
 *
 * `after` must have been checked for `__proto__` keys first.
 */
export function mergeProcessState(
  current: StateModel,
  before: StateModel,
  after: StateModel
): StateModel {
  return mergeRecord(current, before, after)
}

/** Whether two JSON values are equal by value (object keys in any order). */
function sameJsonValue(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (Array.isArray(a)) {
    return (
      Array.isArray(b) &&
      a.length === b.length &&
      a.every((item, index) => sameJsonValue(item, b[index]))
    )
  }
  if (!isRecord(a) || !isRecord(b)) return false
  const keys = Object.keys(a)
  return (
    keys.length === Object.keys(b).length &&
    keys.every((key) => hasOwn(b, key) && sameJsonValue(a[key], b[key]))
  )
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
  /** Whether `snapshot` holds a state taken from a load (the process's, or
   *  a spec's initial one), which the panel's own writes build on. */
  let seeded = false
  let lastSpec: PanelSpec | null | undefined
  let lastState: PanelState
  /** The process's state the snapshot was last taken from: a push that
   *  brings the same one again (a spec alone) keeps the panel's state. */
  let adoptedState: PanelState
  /** See `PanelStore.stateLoads`. */
  let stateLoads = 0
  /** Codeg's part of the state (`/codeg`): absent until the first
   *  `setContext`. */
  let reserved: { context: PanelContext } | undefined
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

  /** `next` with Codeg's part (`/codeg`) as the store holds it. */
  const withReserved = (next: StateModel): StateModel => {
    if (reserved === undefined) {
      if (!hasOwn(next, RESERVED_STATE_KEY)) return next
      const copy = { ...next }
      delete copy[RESERVED_STATE_KEY]
      return copy
    }
    if (next[RESERVED_STATE_KEY] === reserved) return next
    return { ...next, [RESERVED_STATE_KEY]: reserved }
  }

  const commit = (state: StateModel) => {
    const next = withReserved(state)
    if (next === snapshot) return
    snapshot = next
    emit(stateListeners)
  }

  const refuse = (notice: PanelNotice) => {
    console.warn("[Extensions] panel update refused:", notice)
    setStatus({ ...status, notice })
  }

  /** Whether `next` may be drawn: with the spec on screen, or — with none —
   *  as a state alone (its arrays still count). */
  const fits = (next: StateModel): boolean => fitsWorkBudget(status.spec, next)

  /** Apply writes in order, each counted before the next works on it (a
   *  write that stretches an array would make the next copy it in full);
   *  all or nothing. json-render's own no-op detection (`===`) and
   *  immutable writes. Answers whether the writes were taken. */
  const write = (entries: [string, unknown][]): boolean => {
    for (const [path, value] of entries) {
      const refused = isReservedPath(path) ? path : forbiddenWrite(path, value)
      if (refused !== null) {
        refuse({ kind: "forbidden", at: refused })
        return false
      }
    }
    let next = snapshot
    for (const [path, value] of entries) {
      if (getByPath(next, path) === value) continue
      next = immutableSetByPath(next, path, value)
      if (!fits(next)) {
        refuse({ kind: "overBudget" })
        return false
      }
    }
    if (next === snapshot) return true
    // A plain string written into an object's `$state` field makes an
    // expression of what was data: the state as it would be is checked.
    const madeForbidden = findForbiddenExpressionPath(next)
    if (madeForbidden !== null) {
      refuse({ kind: "forbidden", at: madeForbidden })
      return false
    }
    commit(next)
    return true
  }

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

    // The first state is the backend's, else the spec's initial one. After
    // that, a new state from the process is written into the panel's as the
    // patch it is (what changed since the state last taken), so the panel's
    // own writes elsewhere stay; a push of only a spec keeps the state.
    // "New" is measured against the state last taken, not the last one
    // seen: a state that came with a refused spec is still to be taken.
    let candidate: StateModel
    let notice: PanelNotice | null = null
    // Whether this load brings a state to take (the process's, or the
    // spec's initial one) rather than keeping the panel's.
    const bringsState = !(seeded && rawState === adoptedState)
    if (!bringsState) {
      candidate = snapshot
    } else if (isRecord(rawState)) {
      // Checked before it is merged: the merge copies its keys.
      const forbidden = findForbiddenValue(rawState)
      if (forbidden !== null) {
        console.warn("[Extensions] panel state refused at", forbidden)
        notice = { kind: "forbidden", at: forbidden }
        candidate = snapshot
      } else if (seeded) {
        candidate = mergeProcessState(
          snapshot,
          isRecord(adoptedState) ? adoptedState : {},
          rawState
        )
      } else {
        candidate = rawState
      }
    } else {
      candidate = next?.state ?? {}
    }
    if (notice === null && candidate !== snapshot) {
      const forbidden = findForbiddenValue(candidate)
      if (forbidden !== null) {
        console.warn("[Extensions] panel state refused at", forbidden)
        notice = { kind: "forbidden", at: forbidden }
        candidate = snapshot
      }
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
    // Counted when the process's state differs by value from the one last
    // taken (a process repeating its state with each spec, under a new
    // object, brings nothing new), even if it equals what the panel holds.
    if (
      bringsState &&
      notice === null &&
      !(seeded && sameJsonValue(rawState, adoptedState))
    ) {
      stateLoads += 1
    }
    commit(candidate)
    seeded = true
    if (notice === null) adoptedState = rawState
    setStatus({ spec: next, problem: null, notice })
  }

  const store: PanelStore = {
    get: (path) =>
      forbiddenSegmentOf(path) === null ? getByPath(snapshot, path) : undefined,
    set: (path, value) => {
      write([[path, value]])
    },
    trySet: (path, value) => write([[path, value]]),
    update: (updates) => {
      write(
        Object.keys(updates).map((path): [string, unknown] => [
          path,
          updates[path],
        ])
      )
    },
    getSnapshot: () => snapshot,
    getServerSnapshot: () => snapshot,
    subscribe: (listener) => {
      stateListeners.add(listener)
      return () => {
        stateListeners.delete(listener)
      }
    },
    load,
    replace: (next) => {
      const forbidden = findForbiddenValue(next)
      if (forbidden !== null) {
        refuse({ kind: "forbidden", at: forbidden })
        return false
      }
      if (!fits(next)) {
        refuse({ kind: "overBudget" })
        return false
      }
      commit(next)
      return true
    },
    setContext: (context) => {
      reserved = {
        context: {
          folderId: context?.folderId ?? null,
          conversationId: context?.conversationId ?? null,
        },
      }
      commit(snapshot)
    },
    getStatus: () => status,
    stateLoads: () => stateLoads,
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
