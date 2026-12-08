/**
 * Turns that failed in this window, by their failure text: when, and whether
 * the adapter filed them as a usage limit.
 *
 * The live failure line carries the same facts on its block, but a finished
 * turn can be redrawn from the transcript, whose block knows neither. Keyed
 * by the text, the reset line under a failure survives that redraw for as
 * long as the window lives — and a failure from an earlier run, which is not
 * here, draws none (its reset time is long past or unknowable).
 */
const LIMIT = 64
const failures = new Map<string, { at: number; limit: boolean }>()

export function noteTurnFailure(message: string, limit: boolean, at: number) {
  const key = message.trim()
  if (!key) return
  const known = failures.get(key)
  failures.delete(key)
  // The latest failure with this text is the one the newest line is about;
  // an older identical line then states the limit as it stands now.
  failures.set(key, {
    at: Math.max(at, known?.at ?? at),
    limit: limit || known?.limit === true,
  })
  while (failures.size > LIMIT) {
    const oldest = failures.keys().next().value
    if (oldest === undefined) break
    failures.delete(oldest)
  }
}

export function recentTurnFailure(
  message: string
): { at: number; limit: boolean } | null {
  return failures.get(message.trim()) ?? null
}
