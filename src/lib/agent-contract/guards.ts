/**
 * Shared guards of the agent-contract parsers. The wire is Codeg's own, so a
 * parser trusts its shape and only checks the tags of open enums, mapping an
 * unknown one to the enum's catch-all (as the Rust side's `#[serde(other)]`).
 */

export type JsonObject = Record<string, unknown>

export function isRecord(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** `value` when it is one of `known`, else `fallback`. */
export function oneOf<T extends string>(
  value: unknown,
  known: readonly T[],
  fallback: T
): T {
  const names: readonly string[] = known
  return typeof value === "string" && names.includes(value)
    ? (value as T)
    : fallback
}
