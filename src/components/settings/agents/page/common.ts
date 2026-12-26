// Helpers shared by several areas of the agents settings page.

export type AcpTranslator = (
  key: string,
  values?: Record<string, string | number>
) => string

let acpTranslator: AcpTranslator | null = null

export function acpText(
  key: string,
  fallback: string,
  values?: Record<string, string | number>
): string {
  if (!acpTranslator) return fallback
  return acpTranslator(key, values)
}

/** Publishes the page's translator for `acpText`. */
export function setAcpTranslator(translator: AcpTranslator): void {
  acpTranslator = translator
}

/** The same ids in the same order. */
export function sameModelIds(a: readonly string[], b: readonly string[]) {
  return a.length === b.length && a.every((id, i) => id === b[i])
}
