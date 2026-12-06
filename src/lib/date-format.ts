/**
 * Dates written in a language, by formatters made once per language and
 * options. `toLocaleString` and its kin build a new `Intl.DateTimeFormat` on
 * every call that names a language or options — a millisecond or so each in
 * V8 — and a list that writes a time on each of its rows paid that on every
 * row each time it was drawn.
 *
 * `options` must name the fields to write (as each caller here does):
 * without any, `toLocaleTimeString` and `toLocaleDateString` add their own
 * defaults, which a bare formatter does not.
 */

const held = new Map<string, Intl.DateTimeFormat>()

/** The formatter for `locale` and `options`, made once. */
export function dateFormat(
  locale: string | undefined,
  options: Intl.DateTimeFormatOptions
): Intl.DateTimeFormat {
  const key = `${locale ?? ""}\u0000${JSON.stringify(options)}`
  let f = held.get(key)
  if (!f) {
    f = new Intl.DateTimeFormat(locale, options)
    held.set(key, f)
  }
  return f
}

/** `date` written in `locale` with `options`. */
export function formatDate(
  date: Date,
  locale: string | undefined,
  options: Intl.DateTimeFormatOptions
): string {
  return dateFormat(locale, options).format(date)
}
