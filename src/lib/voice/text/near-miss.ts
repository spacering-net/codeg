// Ported from orca's `dictation-near-miss.ts` (MIT, Copyright (c) 2026
// Lovecast Inc.): finds the English words that are a misheard term
// ("Superbase" for "Supabase").

import { createWordFilterLookup } from "./word-filter"

// Shorter terms sit too close to ordinary words ("Vite" and "vote").
const MIN_TERM_LENGTH = 5
const LATIN_LETTERS_RE = /^[a-z]+$/

export type IsCommonWord = (word: string) => boolean

let commonWords: Promise<IsCommonWord> | null = null

/** The common English words, about 120 KB, fetched when first needed. */
export function loadCommonWords(): Promise<IsCommonWord> {
  if (!commonWords) {
    commonWords = import("./common-words").then(({ COMMON_ENGLISH_WORDS }) =>
      createWordFilterLookup(COMMON_ENGLISH_WORDS)
    )
    // A chunk that did not load may the next time.
    commonWords.catch(() => {
      commonWords = null
    })
  }
  return commonWords
}

/** Roughly how a lowercase a-z word sounds: its consonants and where its
 *  vowels fall, after the spellings English writes one sound several ways
 *  ("ph", "c", "x") and the "r" some accents drop ("super" as "supa"). */
function soundKey(word: string): string {
  return word
    .replace(/ph/g, "f")
    .replace(/c(?=[eiy])/g, "s")
    .replace(/[cq]/g, "k")
    .replace(/x/g, "ks")
    .replace(/z/g, "s")
    .replace(/([aeiouy])r(?![aeiouy])/g, "$1")
    .replace(/[aeiouy]+/g, "a")
    .replace(/(.)\1+/g, "$1")
}

function levenshtein(a: string, b: string): number {
  let previous = Array.from({ length: b.length + 1 }, (_, index) => index)
  for (let i = 1; i <= a.length; i++) {
    const current = [i]
    for (let j = 1; j <= b.length; j++) {
      current[j] = Math.min(
        previous[j] + 1,
        current[j - 1] + 1,
        previous[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1)
      )
    }
    previous = current
  }
  return previous[b.length]
}

interface Candidate<T> {
  key: string
  distance: number
  term: T
}

/**
 * For each of a text's words (lowercase), the term it is a near miss of;
 * `null`: none is. `english`: whether the text's Latin words are English,
 * `null` to judge by the words themselves.
 */
export async function findNearMisses<T>(
  words: readonly string[],
  terms: readonly (readonly [key: string, term: T])[],
  english: boolean | null,
  load: () => Promise<IsCommonWord> = loadCommonWords
): Promise<(T | undefined)[] | null> {
  if (english === false) return null
  const bySound = new Map<
    string,
    { key: string; consonants: number; term: T }[]
  >()
  for (const [key, term] of terms) {
    if (key.length < MIN_TERM_LENGTH || !LATIN_LETTERS_RE.test(key)) continue
    const sound = soundKey(key)
    const consonants = sound.replace(/a/g, "").length
    const bucket = bySound.get(sound) ?? []
    bucket.push({ key, consonants, term })
    bySound.set(sound, bucket)
  }
  if (bySound.size === 0) return null

  // Sounding the same and spelled close ("Versal" for "Vercel"), with fewer
  // edits than the consonants that agree, since a term of few consonants
  // ("Sonar") sounds like many words ("Sonner"). Closest first.
  const candidatesOf = (word: string): Candidate<T>[] => {
    if (!LATIN_LETTERS_RE.test(word)) return []
    return (bySound.get(soundKey(word)) ?? [])
      .map(({ key, consonants, term }) => ({
        key,
        term,
        distance: levenshtein(word, key),
        allowed: Math.min(
          Math.floor(Math.max(word.length, key.length) / 3),
          consonants - 1
        ),
      }))
      .filter(({ distance, allowed }) => distance > 0 && distance <= allowed)
      .sort((a, b) => a.distance - b.distance)
  }
  const candidates = words.map(candidatesOf)
  if (candidates.every((list) => list.length === 0)) return null

  const isCommon = await load()
  // An ordinary word or name is never a misheard term, and a term that is
  // itself a word ("Drizzle") is heard right.
  const found = candidates.map((list, i) =>
    list.length === 0 || isCommon(words[i])
      ? undefined
      : list.find(({ key }) => !isCommon(key))?.term
  )
  if (found.every((term) => term === undefined)) return null
  if (english) return found

  // Short words ("I", "a") and the misheard ones say little about the
  // language. Two thirds of the rest must be English: other languages share a
  // few words with it ("den", "part").
  const rest = words.filter((word, i) => word.length > 2 && !found[i])
  const known = rest.filter(isCommon).length
  return rest.length > 0 && known * 3 >= rest.length * 2 ? found : null
}
