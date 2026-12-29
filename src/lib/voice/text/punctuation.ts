// Punctuation in Chinese text, and the spaces SenseVoice puts between
// Japanese words.

import { HAN_RE, KANA_RE } from "./letters"

const FULL_WIDTH: Readonly<Record<string, string>> = {
  ",": "，",
  "?": "？",
  "!": "！",
  ":": "：",
}

// Code between backticks is matched whole so that its marks are passed over.
const MARK_RE = /`[^`\n]*`|([^\S\r\n]*)([,?!:])[^\S\r\n]*/g
const SENTENCE_END_RE = /[。！？!?\n]+|\.(?=\s|$)/g
const WIDE_CHAR_RE = /[\p{Script=Han}\u3000-\u303f\uff00-\uffef”’]/u
// What may follow a mark that ends a word; any other ASCII character glued to
// it makes it part of a number, a time, an address or code.
const GLUED_RE = /^[!-~]$/
const CLOSING_RE = /^["')\]}]$/
const LATIN_WORD_RE = /\p{Script=Latin}+/gu

/** Whether a sentence is Chinese, perhaps with foreign words in it, rather
 *  than a foreign one that mentions a Chinese word. */
function isChinese(sentence: string, told: boolean): boolean {
  if (/\p{Script=Hangul}/u.test(sentence)) return false
  const han = sentence.match(/\p{Script=Han}/gu)?.length ?? 0
  if (han === 0) return false
  const words = sentence.match(LATIN_WORD_RE)?.length ?? 0
  return han * (told ? 3 : 1) >= words
}

/** Gives Chinese sentences full-width `，？！：`. */
export function widenChinesePunctuation(
  text: string,
  language: string | null
): string {
  if (!HAN_RE.test(text) || KANA_RE.test(text)) return text
  if (language === "ja" || language === "ko") return text

  const told = language === "zh" || language === "yue"
  const sentences: { end: number; chinese: boolean }[] = []
  let start = 0
  for (const match of text.matchAll(SENTENCE_END_RE)) {
    const end = match.index + match[0].length
    sentences.push({ end, chinese: isChinese(text.slice(start, end), told) })
    start = end
  }
  sentences.push({
    end: text.length,
    chinese: isChinese(text.slice(start), told),
  })

  return text.replace(
    MARK_RE,
    (
      match: string,
      spaces: string | undefined,
      mark: string | undefined,
      at: number
    ) => {
      if (spaces === undefined || mark === undefined || at === 0) return match
      const markAt = at + spaces.length
      if (!sentences.find(({ end }) => end > markAt)?.chinese) return match
      const next = text.charAt(markAt + 1)
      if (spaces) {
        // `:root`, `!important`, `:)`: it belongs to what follows.
        if (next && !/\s/.test(next) && !HAN_RE.test(next)) return match
      } else if (
        GLUED_RE.test(next) &&
        !CLOSING_RE.test(next) &&
        !(/[?!]/.test(mark) && /[?!]/.test(next)) &&
        !WIDE_CHAR_RE.test(text.charAt(at - 1))
      ) {
        return match
      }
      return FULL_WIDTH[mark] ?? match
    }
  )
}

const JAPANESE = String.raw`[\p{scx=Han}\p{scx=Hiragana}\p{scx=Katakana}\uff01-\uff60]`
const JAPANESE_GAP_RE = new RegExp(
  String.raw`(?<=${JAPANESE})[^\S\r\n]+(?=${JAPANESE})`,
  "gu"
)

/** Closes the gaps between Japanese words; those beside a foreign word or a
 *  number stay. */
export function joinJapaneseWords(
  text: string,
  language: string | null
): string {
  if (language !== "ja" && !KANA_RE.test(text)) return text
  return text.replace(JAPANESE_GAP_RE, "")
}
