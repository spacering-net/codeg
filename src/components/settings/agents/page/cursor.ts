// Cursor: its launch settings, and the picker over the ids `cursor-agent
// models` lists.

import {
  buildCursorModelFamilies,
  decomposeCursorModelId,
  defaultCursorVariant,
  resolveCursorVariant,
  type CursorModelEntry,
  type CursorModelFamily,
  type CursorVariant,
} from "@/lib/cursor-model-variants"

/** Passed as `--model` when a session starts. */
export const CURSOR_MODEL = "CURSOR_MODEL"
/** Codeg's own switch: puts `--force` (Run Everything) before `acp`. */
export const CURSOR_FORCE = "CURSOR_FORCE"

/** The families of what the account lists. A model that is set and not listed
 *  is one of its own, so it is still shown. */
export function cursorFamilies(
  models: readonly CursorModelEntry[],
  model: string
): CursorModelFamily[] {
  const missing = model !== "" && !models.some((entry) => entry.id === model)
  return buildCursorModelFamilies(
    missing
      ? [{ id: model, label: model, isDefault: false }, ...models]
      : [...models]
  )
}

/** The model for another family: what `model` has of thinking, effort and Fast
 *  goes along where that family has it. */
export function cursorModelIn(
  family: CursorModelFamily,
  model: string
): string {
  const want = model
    ? decomposeCursorModelId(model).variant
    : defaultCursorVariant(family)
  const entry = want ? resolveCursorVariant(family, want, null) : null
  return entry?.id ?? family.members[0]?.entry.id ?? ""
}

/** The model with one part of its variant changed. Not every combination
 *  exists: that part holds, the others move to the nearest there is. */
export function cursorModelWith(
  family: CursorModelFamily,
  model: string,
  part: Partial<CursorVariant>
): string {
  const [held] = Object.keys(part) as (keyof CursorVariant)[]
  const want = { ...decomposeCursorModelId(model).variant, ...part }
  return resolveCursorVariant(family, want, held)?.id ?? model
}

/** Permission rules as text, one per line. */
export function parseCursorRules(text: string): string[] {
  return text
    .split("\n")
    .map((rule) => rule.trim())
    .filter(Boolean)
}
