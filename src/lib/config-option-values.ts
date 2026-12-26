import type { SessionConfigOptionInfo } from "@/lib/types"

// A config option's value in the string form picks, saved defaults and the
// backend use: a choice's id, `"true"` or `"false"` for a switch.

/** Whether `value` is one the option can take. */
export function configOptionOffers(
  option: SessionConfigOptionInfo,
  value: string
): boolean {
  if (option.kind.type === "boolean")
    return value === "true" || value === "false"
  return (
    option.kind.options.some((o) => o.value === value) ||
    option.kind.groups.some((g) => g.options.some((o) => o.value === value))
  )
}

/** The option's current value. */
export function configOptionValue(option: SessionConfigOptionInfo): string {
  return option.kind.type === "boolean"
    ? String(option.kind.current_value)
    : option.kind.current_value
}

/** `option` on `value`; itself when it is there already. */
export function configOptionAt(
  option: SessionConfigOptionInfo,
  value: string
): SessionConfigOptionInfo {
  if (configOptionValue(option) === value) return option
  return option.kind.type === "boolean"
    ? { ...option, kind: { ...option.kind, current_value: value === "true" } }
    : { ...option, kind: { ...option.kind, current_value: value } }
}
