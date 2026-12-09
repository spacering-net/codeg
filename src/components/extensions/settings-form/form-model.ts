/**
 * The settings form's model, without React: what each field shows, how an
 * edit is parsed back into a JSON value, and which values a save writes
 * (plan §8.2 "扩展设置", §3.2 `contributes.settings`).
 *
 * Rules the backend applies again (`codeg_extension::settings::validate_values`):
 * a value fits its field's type, `enum`, `min`/`max`; a required field has a
 * value (a declared default counts, an empty string does not). Secret fields
 * never appear among the values: they are written one at a time.
 */

import type {
  SettingField,
  SettingsProblem,
  SettingsSchema,
  SettingsView,
} from "@/lib/extensions/types.gen"

/** What a field is edited with. */
export type FieldControl =
  | "secret"
  | "choice"
  | "boolean"
  | "number"
  | "multiline"
  | "text"

/** One field's edit state. A choice is the index into `enum` as a string
 *  (`""` = nothing chosen), so values of any JSON type fit a `<Select>`. */
export type FieldDraft =
  | { kind: "text"; text: string }
  | { kind: "boolean"; checked: boolean }
  | { kind: "choice"; choice: string }

/** The whole form's edit state. */
export interface FormDraft {
  drafts: Record<string, FieldDraft>
  /** Keys a save writes: the stored ones and the ones the user edited.
   *  Others are left out, so the declared default keeps applying. */
  explicit: Record<string, boolean>
}

/** A problem found before saving: the backend's, plus two parse failures. */
export type FormProblem =
  | SettingsProblem
  | { kind: "notANumber" }
  | { kind: "notAnInteger" }

/** The non-secret values a save would write, or what stops it. */
export interface BuiltValues {
  values: Record<string, unknown>
  errors: Record<string, FormProblem>
}

/** The schema's fields in form order. */
export function schemaFields(
  schema: SettingsSchema | null | undefined
): SettingField[] {
  return schema?.fields ?? []
}

/** Whether `field` offers a fixed list of values. */
export function isChoiceField(field: SettingField): boolean {
  return Array.isArray(field.enum) && field.enum.length > 0
}

/** What `field` is edited with. */
export function fieldControl(field: SettingField): FieldControl {
  if (field.secret) return "secret"
  if (isChoiceField(field)) return "choice"
  switch (field.type) {
    case "boolean":
      return "boolean"
    case "number":
    case "integer":
      return "number"
    case "string":
      return field.multiline ? "multiline" : "text"
  }
}

/** JSON equality for the plain values a manifest can declare. */
export function jsonEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (
    a === null ||
    b === null ||
    typeof a !== "object" ||
    typeof b !== "object"
  ) {
    return false
  }
  return JSON.stringify(a) === JSON.stringify(b)
}

/** A JSON value as text a person can read (enum values without a title). */
export function valueText(value: unknown): string {
  if (typeof value === "string") return value
  if (value === undefined) return ""
  return JSON.stringify(value) ?? ""
}

/** A value with nothing in it: absent, `null` or the empty string. */
export function isBlank(value: unknown): boolean {
  return value === undefined || value === null || value === ""
}

function hasOwn(object: object, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(object, key)
}

/**
 * An empty map keyed by setting keys. Keys may be any of
 * `[A-Za-z0-9_.-]{1,128}`, `__proto__` and `constructor` included, so these
 * maps have no prototype: writing `__proto__` stores an entry and reading
 * `toString` finds nothing.
 */
export function keyedRecord<T>(): Record<string, T> {
  return Object.create(null) as Record<string, T>
}

/** `record[key]` when `record` has its own entry `key`, else `undefined`. */
export function ownEntry<T>(
  record: Record<string, T>,
  key: string
): T | undefined {
  return hasOwn(record, key) ? record[key] : undefined
}

function withEntry<T>(
  record: Record<string, T>,
  key: string,
  value: T
): Record<string, T> {
  const next = keyedRecord<T>()
  for (const name of Object.keys(record)) next[name] = record[name]
  next[key] = value
  return next
}

/** The edit state showing `value` (`undefined`: nothing stored, no default). */
export function draftFromValue(
  field: SettingField,
  value: unknown
): FieldDraft {
  switch (fieldControl(field)) {
    case "choice": {
      const index = (field.enum ?? []).findIndex((candidate) =>
        jsonEqual(candidate, value)
      )
      return { kind: "choice", choice: index >= 0 ? String(index) : "" }
    }
    case "boolean":
      return { kind: "boolean", checked: value === true }
    default:
      if (isBlank(value)) return { kind: "text", text: "" }
      if (typeof value === "string") return { kind: "text", text: value }
      if (typeof value === "number")
        return { kind: "text", text: String(value) }
      return { kind: "text", text: valueText(value) }
  }
}

/** The form as `view` holds it: stored values, else the declared defaults. */
export function initialDraft(view: SettingsView): FormDraft {
  const values = (view.values ?? {}) as Record<string, unknown>
  const drafts = keyedRecord<FieldDraft>()
  const explicit = keyedRecord<boolean>()
  for (const field of schemaFields(view.schema)) {
    if (field.secret) continue
    const stored = hasOwn(values, field.key)
    drafts[field.key] = draftFromValue(
      field,
      stored ? values[field.key] : field.default
    )
    if (stored) explicit[field.key] = true
  }
  return { drafts, explicit }
}

/** `form` with `key` edited to `draft`. */
export function editDraft(
  form: FormDraft,
  key: string,
  draft: FieldDraft
): FormDraft {
  return {
    drafts: withEntry(form.drafts, key, draft),
    explicit: withEntry(form.explicit, key, true),
  }
}

// A decimal number as people type it: optional sign, digits with an optional
// fraction (or a bare fraction), optional exponent. No hex, no `Infinity`.
const NUMBER_PATTERN = /^[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?$/

/** The number in `text`, `null` for blank text, or a parse problem. */
export function parseNumberText(
  text: string,
  integer: boolean
): { value: number | null } | { problem: FormProblem } {
  const trimmed = text.trim()
  if (trimmed === "") return { value: null }
  if (!NUMBER_PATTERN.test(trimmed)) return { problem: { kind: "notANumber" } }
  const value = Number(trimmed)
  if (!Number.isFinite(value)) return { problem: { kind: "notANumber" } }
  if (integer && !Number.isSafeInteger(value)) {
    return { problem: { kind: "notAnInteger" } }
  }
  return { value }
}

/** `min`/`max` of a number field. */
export function rangeProblem(
  field: SettingField,
  value: number
): FormProblem | null {
  if (typeof field.min === "number" && value < field.min) {
    return { kind: "belowMin", min: field.min }
  }
  if (typeof field.max === "number" && value > field.max) {
    return { kind: "aboveMax", max: field.max }
  }
  return null
}

/** Whether the declared default gives `field` a value (`required` rule). */
function defaultFills(field: SettingField): boolean {
  return !isBlank(field.default)
}

/** The draft's value: `undefined` when nothing is entered or chosen. */
function draftValue(
  field: SettingField,
  draft: FieldDraft | undefined
): { value: unknown } | { problem: FormProblem } {
  if (!draft) return { value: undefined }
  switch (draft.kind) {
    case "boolean":
      return { value: draft.checked }
    case "choice": {
      if (draft.choice === "") return { value: undefined }
      const options = field.enum ?? []
      const index = Number(draft.choice)
      if (!Number.isInteger(index) || index < 0 || index >= options.length) {
        return { value: undefined }
      }
      const chosen = options[index]
      // The manifest does not tie `enum` to `min`/`max`; the backend checks
      // both, so a listed number outside the range is refused here too.
      if (typeof chosen === "number") {
        const outOfRange = rangeProblem(field, chosen)
        if (outOfRange) return { problem: outOfRange }
      }
      return { value: chosen }
    }
    case "text": {
      if (field.type === "number" || field.type === "integer") {
        const parsed = parseNumberText(draft.text, field.type === "integer")
        if ("problem" in parsed) return parsed
        if (parsed.value === null) return { value: undefined }
        const outOfRange = rangeProblem(field, parsed.value)
        if (outOfRange) return { problem: outOfRange }
        return { value: parsed.value }
      }
      return { value: draft.text }
    }
  }
}

/**
 * The non-secret values a save writes (the whole set: it replaces what is
 * stored), or the problems to fix first. Keys the schema no longer declares
 * and secret keys are dropped, which is how a save repairs `unknownKey` and
 * `secretInValues`.
 */
export function buildValues(
  schema: SettingsSchema | null | undefined,
  form: FormDraft
): BuiltValues {
  const values = keyedRecord<unknown>()
  const errors = keyedRecord<FormProblem>()
  for (const field of schemaFields(schema)) {
    if (field.secret) continue
    const key = field.key
    const draft = ownEntry(form.drafts, key)
    // A required switch without a default writes what it shows: "off" is a
    // value, and there is no other way to choose it.
    const showsItsValue =
      field.required && draft?.kind === "boolean" && !defaultFills(field)
    if (ownEntry(form.explicit, key) !== true && !showsItsValue) {
      if (field.required && !defaultFills(field)) {
        errors[key] = { kind: "required" }
      }
      continue
    }
    const result = draftValue(field, draft)
    if ("problem" in result) {
      errors[key] = result.problem
      continue
    }
    const { value } = result
    if (value === undefined) {
      // Nothing entered: leave the key out, so the default (if any) applies.
      if (field.required && !defaultFills(field)) {
        errors[key] = { kind: "required" }
      }
      continue
    }
    if (value === "") {
      if (field.required) {
        errors[key] = { kind: "required" }
        continue
      }
      // Stored empty, emptied on purpose, or an empty `enum` option: keep
      // it empty (an absent key would mean "use the default" instead).
      values[key] = ""
      continue
    }
    values[key] = value
  }
  return { values, errors }
}
