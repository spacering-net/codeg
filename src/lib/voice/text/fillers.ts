// Ported from orca's `dictation-filler-words.ts` (MIT, Copyright (c) 2026
// Lovecast Inc.), with fillers found inside unspaced Chinese and Japanese.

import {
  HAN_RE,
  KANA_RE,
  NON_LATIN_LANGUAGES,
  NON_LATIN_LETTER_RE,
  UNSPACED,
} from "./letters"

// Sounds people make while thinking. Never words with meaning ("like", "so",
// "那个", "그").
const LATIN_FILLERS: Readonly<Record<string, string>> = {
  en: "u+m+|u+h+m*|er|e+r+m+|h+m+|m{3,}",
  de: "ä+h+m*|ö+h+m*|e+h+m+|h+m+|m{3,}",
  es: "e+h{2,}|e+h+m+|e+m+|h+m+|m{3,}",
  fr: "e+u+h+|h+e+u+|h+u+m+|h+m+|m{3,}",
  it: "e+h{2,}|e+h+m+|u+h+m+|h+m+|m{3,}",
  pt: "h+ã+|ã+h+|h+u+m+|h+m+|m{3,}",
  nl: "e+h+m*|u+h+m*|h+m+|m{3,}",
}
// For any other language: English ones that are no word elsewhere ("um" is
// German and Portuguese, "er" German).
const NEUTRAL_FILLERS = "u+h+m*|u+m{2,}|e+r+m+|h+m+|m{3,}"

const LETTER = String.raw`[\p{L}\p{N}\p{M}]`
const WORD_CHAR = String.raw`(?:(?![${UNSPACED}])[\p{L}\p{N}\p{M}_/'’\-])`
// Nothing joins it to a word; a dot only does inside a name like "um.txt".
const standalone = (fillers: string): string =>
  String.raw`(?<!${WORD_CHAR}|${WORD_CHAR}\.)(?:${fillers})(?!${WORD_CHAR}|\.${WORD_CHAR})`

// 嗯 alone is also "yes", so only the one a pause follows goes.
const HESITANT_NG = String.raw`嗯+(?=[^\S\r\n]*[，,、…])`
// 额 is part of many words ("额度", "名额"), so it has to stand alone.
const LONE_E = String.raw`(?<!${LETTER})[额額]+(?!${LETTER})`
// 呃 is in no Mandarin word but 打呃 and 呃逆, so it goes anywhere.
const MANDARIN_FILLERS = `(?<![打嗯呃])嗯*呃[嗯呃]*(?![逆嗯呃])|${HESITANT_NG}|${LONE_E}`
// In Cantonese 呃 is also "to cheat".
const CANTONESE_FILLERS = `(?<!${LETTER})呃+(?!${LETTER})|${HESITANT_NG}|${LONE_E}`
const CANTONESE_RE = /[嘅咗喺哋嘢冇嗰嚟啲]/
// The longer ones may touch the next word; a hiragana there may be their own
// ("えっとね").
const JAPANESE_FILLERS = String.raw`(?<!${LETTER})(?:えと(?!${LETTER})|(?:え[ーえっ]+と|えー+|あのー+|うー+ん|んー+)(?![\p{Script=Hiragana}ー]))`

// "hm?" and "eh!" are a question and a call.
const NOT_ASKED = String.raw`(?!\s*[?？\u061F!！])`
// The comma or ellipsis after a filler goes with it; one before it stays, since
// it may be the sentence's own ("OK, um, let's go").
const TRAILING_PAUSE = String.raw`(?:\s*(?:[,，、\u060C]|…+|\.{3}))?\s*`

const SENTENCE_END_CHARS = ".!?。！？\u061F"
const SENTENCE_END_RE = new RegExp(`^[${SENTENCE_END_CHARS}]+\\s*`, "u")
// A comma left in front of a removed filler that ended the sentence.
const TRAILING_SOFT_PUNCTUATION_RE = /[\s,，、\u060C]+$/u

function fillerPattern(text: string, language: string | null): RegExp {
  const spaced = [
    LATIN_FILLERS[language ?? ""] ??
      (NON_LATIN_LETTER_RE.test(text) || NON_LATIN_LANGUAGES.has(language ?? "")
        ? `u+m+|${NEUTRAL_FILLERS}`
        : NEUTRAL_FILLERS),
  ]
  if (/\p{Script=Hangul}/u.test(text)) spaced.push("으*음+|흠+")
  if (/\p{Script=Arabic}/u.test(text)) spaced.push("آ{2,}|[إا]?م{3,}")
  if (language === "ru") spaced.push("э+м*|х+м+|м{3,}")
  const fillers = [standalone(spaced.join("|"))]
  if (KANA_RE.test(text)) {
    fillers.push(JAPANESE_FILLERS)
  } else if (HAN_RE.test(text) && language !== "ja" && language !== "ko") {
    fillers.push(
      language === "yue" || CANTONESE_RE.test(text)
        ? CANTONESE_FILLERS
        : MANDARIN_FILLERS
    )
  }
  return new RegExp(
    `(${fillers.join("|")})${NOT_ASKED}${TRAILING_PAUSE}`,
    "giu"
  )
}

// In mixed-case text an all-caps "UM" is more likely a name than a sound.
function isAllCaps(word: string): boolean {
  return (
    word.length > 1 &&
    word === word.toUpperCase() &&
    word !== word.toLowerCase()
  )
}

function capitalizeLowercaseWord(text: string): string {
  const word = /^\p{L}+/u.exec(text)?.[0]
  if (!word || word !== word.toLowerCase()) return text
  return text.charAt(0).toUpperCase() + text.slice(1)
}

/** Drops filler sounds and the pause after them; text with none comes back
 *  unchanged. */
export function removeFillerWords(
  text: string,
  language: string | null
): string {
  let out = ""
  let cursor = 0
  let capitalizeNext = false
  // Some models write everything in capitals, where "UM" is still a sound.
  const caseless = text === text.toUpperCase()
  const keep = (segment: string): void => {
    if (!segment) return
    out += capitalizeNext ? capitalizeLowercaseWord(segment) : segment
    capitalizeNext = false
  }
  for (const match of text.matchAll(fillerPattern(text, language))) {
    const filler = match[1]
    if (!caseless && isAllCaps(filler)) continue
    keep(text.slice(cursor, match.index))
    cursor = match.index + match[0].length
    const before = out.trimEnd()
    const atSentenceStart =
      before === "" || SENTENCE_END_CHARS.includes(before.slice(-1))
    const sentenceEnd = SENTENCE_END_RE.exec(text.slice(cursor))
    if (sentenceEnd && atSentenceStart) {
      // "Um." on its own goes entirely.
      cursor += sentenceEnd[0].length
    } else if (sentenceEnd) {
      // "we should, um." keeps its full stop.
      out = out.replace(TRAILING_SOFT_PUNCTUATION_RE, "")
    }
    // Only a capitalized "Um" began a sentence the next word now begins.
    capitalizeNext ||=
      atSentenceStart && filler.charAt(0) !== filler.charAt(0).toLowerCase()
  }
  if (cursor === 0) return text
  if (cursor === text.length) {
    out = out.replace(TRAILING_SOFT_PUNCTUATION_RE, "")
  } else {
    keep(text.slice(cursor))
  }
  return out.trim()
}
