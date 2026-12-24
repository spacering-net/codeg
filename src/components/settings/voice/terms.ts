// The user's terms as a text: one a line, `word = heard, heard`.

import {
  MAX_TERM_CHARS,
  MAX_TERM_HEARD,
  MAX_TERMS,
  type VoiceTerm,
} from "@/lib/voice/types"

export interface ParsedTerms {
  /** Within the limits: what is over them is cut, as the backend would. */
  terms: VoiceTerm[]
  /** More than {@link MAX_TERMS} were written. */
  tooMany: boolean
  /** The first word or misheard form over {@link MAX_TERM_CHARS}. */
  tooLong: string | null
  /** The first word with more than {@link MAX_TERM_HEARD} misheard forms. */
  tooManyHeard: string | null
}

/** Whether something of the text would not be kept. */
export function isOverLimit(parsed: ParsedTerms): boolean {
  return (
    parsed.tooMany || parsed.tooLong !== null || parsed.tooManyHeard !== null
  )
}

export function parseTerms(text: string): ParsedTerms {
  let tooLong: string | null = null
  const fit = (raw: string): string => {
    const value = raw.trim()
    const chars = Array.from(value)
    if (chars.length <= MAX_TERM_CHARS) return value
    tooLong ??= value
    return chars.slice(0, MAX_TERM_CHARS).join("").trim()
  }

  // A word written twice is one term with the misheard forms of both.
  const byWord = new Map<string, string[]>()
  for (const line of text.split(/\r?\n/)) {
    const at = line.search(/[=＝]/)
    const word = fit(at < 0 ? line : line.slice(0, at))
    if (!word) continue
    const heard = byWord.get(word) ?? []
    byWord.set(word, heard)
    if (at < 0) continue
    for (const part of line.slice(at + 1).split(/[,，、]/)) {
      const form = fit(part)
      if (form && !heard.includes(form)) heard.push(form)
    }
  }

  let tooManyHeard: string | null = null
  const terms = Array.from(byWord, ([word, heard]): VoiceTerm => {
    if (heard.length > MAX_TERM_HEARD) tooManyHeard ??= word
    return { word, heard: heard.slice(0, MAX_TERM_HEARD) }
  })
  return {
    terms: terms.slice(0, MAX_TERMS),
    tooMany: terms.length > MAX_TERMS,
    tooLong,
    tooManyHeard,
  }
}

export function formatTerms(terms: readonly VoiceTerm[]): string {
  return terms
    .map(({ word, heard }) =>
      heard.length > 0 ? `${word} = ${heard.join(", ")}` : word
    )
    .join("\n")
}
