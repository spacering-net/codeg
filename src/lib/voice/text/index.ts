// What is set right in a recognized text by rule: punctuation, filler words,
// simplified or traditional characters, the user's terms.

import type { VoiceTerm } from "../types"
import { chineseConverterFor, type Convert } from "./chinese-script"
import { removeFillerWords } from "./fillers"
import { joinJapaneseWords, widenChinesePunctuation } from "./punctuation"
import { spellTerms } from "./terms"

export interface CleanOptions {
  /** What the recognizer heard or was told to expect (ISO 639-1, `yue`). */
  language: string | null
  /** The settings' language; `null`: automatic. */
  settingLanguage: string | null
  /** The page's locale (`zh-CN`, `zh-TW`…): decides the characters Chinese
   *  is written in. */
  uiLocale: string
  removeFillers: boolean
  terms: readonly VoiceTerm[]
  /** The local model that wrote the text; some need repairs of their own. */
  modelId?: string | null
  /** The text was polished by an agent after it was cleaned once: only the
   *  characters and the terms are set right again. */
  polished?: boolean
}

/** It writes Japanese with spaces between the words. */
const SENSEVOICE_MODEL_ID = "sensevoice-small-q8"

/** The words someone spoke matter more than any repair: a step that fails
 *  leaves the text as it got it. */
async function attempt(
  text: string,
  step: (text: string) => string | Promise<string>
): Promise<string> {
  try {
    return await step(text)
  } catch (error) {
    console.warn("[voice] a text cleanup step failed", error)
    return text
  }
}

async function converterOrNull(
  text: string,
  options: Parameters<typeof chineseConverterFor>[1]
): Promise<Convert | null> {
  try {
    return await chineseConverterFor(text, options)
  } catch (error) {
    console.warn("[voice] the Chinese dictionary did not load", error)
    return null
  }
}

export async function cleanTranscript(
  text: string,
  options: CleanOptions
): Promise<string> {
  const { settingLanguage, uiLocale, terms, modelId, polished } = options
  const language =
    (options.language ?? settingLanguage)?.toLowerCase().split(/[-_]/)[0] ||
    null

  let out = text.trim()
  if (!polished) {
    if (modelId === SENSEVOICE_MODEL_ID) {
      out = await attempt(out, (it) => joinJapaneseWords(it, language))
    }
    out = await attempt(out, (it) => widenChinesePunctuation(it, language))
    if (options.removeFillers) {
      out = await attempt(out, (it) => removeFillerWords(it, language))
    }
  }
  const convert = await converterOrNull(out, {
    language,
    settingLanguage,
    uiLocale,
  })
  if (convert) out = await attempt(out, convert)
  out = await attempt(out, (it) => spellTerms(it, { terms, language, convert }))
  return out.trim()
}
