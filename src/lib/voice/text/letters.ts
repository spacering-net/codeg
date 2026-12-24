// Character classes the text rules share, as sources for `u` regexes.

/** Scripts written without spaces: a neighbor in one of them ends a word. */
export const UNSPACED = String.raw`\p{scx=Han}\p{scx=Hiragana}\p{scx=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}`

/** A letter or digit of a script that puts spaces between words. */
export const SPACED_LETTER = String.raw`(?:(?![${UNSPACED}])[\p{L}\p{M}\p{N}])`

export const HAN_RE = /\p{Script=Han}/u
export const KANA_RE = /[\p{Script=Hiragana}\p{Script=Katakana}]/u
export const NON_LATIN_LETTER_RE = /(?=\p{L})\P{Script=Latin}/u

/** Languages whose own words are never in Latin letters, so that a Latin word
 *  among them is nearly always English. */
export const NON_LATIN_LANGUAGES: ReadonlySet<string> = new Set([
  "zh",
  "yue",
  "ja",
  "ko",
  "ar",
  "ru",
])
