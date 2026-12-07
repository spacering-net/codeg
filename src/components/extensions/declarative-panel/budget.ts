/**
 * The work budget of a json-render panel (plan §8.3; the algorithm of the
 * v2.2 plan §3.3). json-render 0.21 renders whatever a spec and its state
 * add up to: an element listed many times over, a repeat over a huge array,
 * repeats nested in repeats. Before a spec and a state go to the renderer the
 * work they make is counted, and a panel over budget is not drawn at all —
 * never half of it.
 *
 * What counts:
 * - every item of every array in the state, rendered or not (v2.2: the
 *   panel's own arrays count against the same budget) — a chart's data, a
 *   list kept for later, a sparse array a write stretched out;
 * - then, walking from the root the way json-render renders: every child and
 *   every slot entry visited, 1; every item of a repeated array, 1 plus the
 *   whole subtree its children make for that item — counted before
 *   json-render's per-item `visible` filter, which goes over every item
 *   anyway.
 *
 * The count stops as soon as it is over. It runs on the very state the
 * renderer is about to get (see the panel store), so a large array pushed by
 * the process or written by the panel itself is counted too.
 *
 * Imports json-render: only the lazily loaded panel may import this.
 */

import {
  getByPath,
  resolveRepeatItemStatePath,
  resolveRepeatStatePath,
  type Spec,
  type StateModel,
} from "@json-render/core"

/** Most elements a panel spec may declare. */
export const MAX_PANEL_ELEMENTS = 2000

/** Most units of work a panel may make (see the module comment). */
export const PANEL_WORK_BUDGET = 5000

const hasOwn = (object: object, key: string): boolean =>
  Object.prototype.hasOwnProperty.call(object, key)

function keyList(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((key): key is string => typeof key === "string")
    : []
}

/**
 * Whether rendering `spec` with `state` stays within `budget` units of work.
 * The spec must be free of child cycles (`hasChildCycle`): the walk follows
 * children as the renderer does. Without a spec, only the state's arrays
 * count.
 */
export function fitsWorkBudget(
  spec: Spec | null,
  state: StateModel,
  budget: number = PANEL_WORK_BUDGET
): boolean {
  let left = budget
  const spend = (units = 1): boolean => {
    left -= units
    return left >= 0
  }

  // The state's arrays, by length: a sparse array costs what json-render
  // would go through, and is never walked past the budget.
  const seen = new Set<object>()
  const pending: unknown[] = [state]
  while (pending.length > 0) {
    const value = pending.pop()
    if (typeof value !== "object" || value === null || seen.has(value)) {
      continue
    }
    seen.add(value)
    if (Array.isArray(value)) {
      if (!spend(value.length)) return false
      for (let index = 0; index < value.length; index += 1) {
        pending.push(value[index])
      }
    } else {
      for (const key of Object.keys(value)) {
        pending.push((value as Record<string, unknown>)[key])
      }
    }
  }

  if (spec === null) return true
  const { elements } = spec

  /** `basePath`: the repeat item the element is rendered for, as
   *  json-render's repeat scope carries it. */
  const visit = (key: string, basePath: string | undefined): boolean => {
    if (!hasOwn(elements, key)) return true
    const element = elements[key]
    if (typeof element !== "object" || element === null) return true
    const children = keyList(element.children)

    if (element.repeat) {
      const statePath = resolveRepeatStatePath(
        element.repeat.statePath,
        basePath
      )
      if (statePath !== undefined) {
        const items = getByPath(state, statePath)
        const count = Array.isArray(items) ? items.length : 0
        for (let index = 0; index < count; index += 1) {
          if (!spend()) return false
          const itemPath = resolveRepeatItemStatePath(statePath, index)
          for (const child of children) {
            if (!spend() || !visit(child, itemPath)) return false
          }
        }
      }
    } else {
      for (const child of children) {
        if (!spend() || !visit(child, basePath)) return false
      }
    }

    const slots: unknown = element.slots
    if (typeof slots === "object" && slots !== null) {
      for (const slot of Object.values(slots)) {
        for (const child of keyList(slot)) {
          if (!spend() || !visit(child, basePath)) return false
        }
      }
    }
    return true
  }

  return visit(spec.root, undefined)
}
