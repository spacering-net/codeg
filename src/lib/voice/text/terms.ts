// Writes the user's terms their way. Ported from orca's
// `dictation-term-spelling.ts` (MIT, Copyright (c) 2026 Lovecast Inc.); that a
// term's own spelling beats another's "heard as" is from t3code's
// `customWords.ts` (MIT, Copyright (c) 2026 T3 Tools Inc.).

import {
  MAX_TERM_CHARS,
  MAX_TERM_HEARD,
  MAX_TERMS,
  type VoiceTerm,
} from "../types"
import {
  NON_LATIN_LANGUAGES,
  NON_LATIN_LETTER_RE,
  SPACED_LETTER,
  UNSPACED,
} from "./letters"
import { findNearMisses, type IsCommonWord } from "./near-miss"

// Symbols that belong to a name ("C#", "C++", "@codeg") count as part of a
// word, so a term never doubles them.
const WORD_RE = new RegExp(`(?:${SPACED_LETTER}|[#+@$&])+`, "gu")
const UNSPACED_RE = new RegExp(`[${UNSPACED}]`, "u")
// What may sit between the words of one term: spaces, or one joiner as in
// "on-change" or "stt-worker.ts".
const JOINING_GAP_RE = /^(?:[^\S\r\n]+|[-_./'’])$/
const APOSTROPHE_RE = /['’]/
// A term's own first and last marks, as in ".NET", "/compact" or "Yahoo!".
const EDGE_MARKS_RE = /^([-_./]*)[\s\S]*?([-_./!?]*)$/
// Addresses and dotted names ("github.com", "vercel.json"): a term is written
// there only when it is the whole of one ("Next.js").
const ADDRESS_RE = new RegExp(
  String.raw`(?:[a-z][a-z\d+.\-]*:\/\/|www\.)[^\s${UNSPACED}]+|[\w@+\-]+(?:\.\w+)+(?:[/:?#][^\s${UNSPACED}]*)?`,
  "giu"
)
// Code an agent marked as such while polishing: its case is what it is.
const CODE_SPAN_RE = /`[^`\n]+`/g
// Korean particles and copula endings, written onto the noun before them.
const KOREAN_PARTICLES: ReadonlySet<string> = new Set(
  "은 는 이 가 을 를 의 에 엔 에서 에선 에게 에게서 한테 께 께서 로 으로 로서 으로서 와 과 랑 이랑 하고 도 만 까지 부터 보다 처럼 만큼 마다 밖에 조차 마저 나 이나 라도 이라도 란 이란 요 야 이야 이다 입니다 이에요 예요 이고 인데 라고 이라고 라는 이라는".split(
    " "
  )
)
const MAX_PARTICLE_LENGTH = 3
const MAX_WORDS_PER_TERM = 8

interface Spelling {
  word: string
  lead: string
  trail: string
  /** The text must have `lead` too: "net" is not ".NET". */
  needsLead: boolean
  /** Without one of its own, "I'd" is not "ID". */
  apostrophe: boolean
}

interface Dictionary {
  /** By {@link spacedKey}. */
  spaced: Map<string, Spelling>
  longestKey: number
  /** By {@link unspacedKey}: spellings with Chinese, Japanese… in them, which
   *  can only be found inside a longer run of letters. */
  unspaced: Map<string, string>
  unspacedRe: RegExp | null
  /** The terms themselves, for near misses. */
  terms: [key: string, spelling: Spelling][]
}

export interface TermOptions {
  terms: readonly VoiceTerm[]
  language: string | null
  /** What the text's Chinese was converted with: the user may have written
   *  the terms in the other script. */
  convert: ((text: string) => string) | null
  loadCommonWords?: () => Promise<IsCommonWord>
}

// "Use Effect", "use-effect" and "useEffect" all key as "useeffect".
function spacedKey(text: string): string {
  return (text.normalize("NFKC").toLowerCase().match(WORD_RE) ?? []).join("")
}

function unspacedKey(text: string): string {
  return text.toLowerCase().replace(/\s+/g, "")
}

function normalize(text: string): string {
  return text.trim().replace(/\s+/g, " ")
}

function buildDictionary(
  terms: readonly VoiceTerm[],
  convert: ((text: string) => string) | null
): Dictionary {
  const entries = terms.slice(0, MAX_TERMS).flatMap((term) => {
    const word = normalize(term.word)
    if (!word || Array.from(word).length > MAX_TERM_CHARS) return []
    const heard = term.heard.slice(0, MAX_TERM_HEARD).map(normalize)
    return [{ word, heard: heard.filter(Boolean) }]
  })

  const spaced = new Map<string, Spelling>()
  const unspaced = new Map<string, string>()
  // The first spelling of a key wins.
  const add = (source: string, word: string, own: boolean): void => {
    if (UNSPACED_RE.test(source)) {
      const key = unspacedKey(source)
      // One character is part of too many words.
      if (Array.from(key).length > 1 && !unspaced.has(key)) {
        unspaced.set(key, word)
      }
      return
    }
    const key = spacedKey(source)
    if (!key || spaced.has(key)) return
    const [, lead = "", trail = ""] = EDGE_MARKS_RE.exec(word) ?? []
    spaced.set(key, {
      word,
      lead,
      trail,
      needsLead: own && lead !== "",
      apostrophe: APOSTROPHE_RE.test(source),
    })
  }
  const addBothScripts = (source: string, word: string, own: boolean) => {
    add(source, word, own)
    if (convert) add(convert(source), word, own)
  }
  // Every term keeps itself, before any "heard as": the text is cleaned again
  // after polishing, and what one term wrote must not become another.
  for (const { word } of entries) addBothScripts(word, word, true)
  const preferred = (word: string): string =>
    (UNSPACED_RE.test(word)
      ? unspaced.get(unspacedKey(word))
      : spaced.get(spacedKey(word))?.word) ?? word
  for (const { word, heard } of entries) {
    for (const source of heard) addBothScripts(source, preferred(word), false)
  }

  return {
    spaced,
    longestKey: Math.max(0, ...[...spaced.keys()].map((key) => key.length)),
    unspaced,
    unspacedRe: unspacedPattern([...unspaced.keys()]),
    terms: entries.flatMap(({ word }) => {
      const key = UNSPACED_RE.test(word) ? "" : spacedKey(word)
      const spelling = spaced.get(key)
      return spelling ? [[key, spelling] as [string, Spelling]] : []
    }),
  }
}

/** Longest first: a short spelling can be the start of a longer one ("ギット"
 *  in "ギットハブ"). */
function unspacedPattern(keys: readonly string[]): RegExp | null {
  if (keys.length === 0) return null
  const startsSpaced = new RegExp(`^${SPACED_LETTER}`, "u")
  const endsSpaced = new RegExp(`${SPACED_LETTER}$`, "u")
  const branches = [...keys]
    .sort((a, b) => b.length - a.length)
    .map((key) => {
      const body = Array.from(key, (char) =>
        char.replace(/[.*+?^${}()|[\]\\/]/, "\\$&")
      ).join(String.raw`[^\S\r\n]*`)
      return (
        (startsSpaced.test(key) ? `(?<!${SPACED_LETTER})` : "") +
        body +
        (endsSpaced.test(key) ? `(?!${SPACED_LETTER})` : "")
      )
    })
  return new RegExp(branches.join("|"), "giu")
}

/** One Korean particle, or two written together ("에서는"). */
function isKoreanParticles(text: string): boolean {
  if (KOREAN_PARTICLES.has(text)) return true
  for (let n = 1; n < text.length && n <= MAX_PARTICLE_LENGTH; n++) {
    if (
      KOREAN_PARTICLES.has(text.slice(0, n)) &&
      KOREAN_PARTICLES.has(text.slice(n))
    ) {
      return true
    }
  }
  return false
}

/** The term `prefix + key` names once the Korean particles at the end of
 *  `key` are set aside. At least two letters of `key` stay: one before a
 *  particle is too often the start of another word ("고" in "고가"). */
function termBeforeParticles(
  spaced: ReadonlyMap<string, Spelling>,
  prefix: string,
  key: string
): { spelling: Spelling; particles: string } | null {
  const longestCut = Math.min(2 * MAX_PARTICLE_LENGTH, key.length - 2)
  for (let cut = 1; cut <= longestCut; cut++) {
    const particles = key.slice(-cut)
    if (!isKoreanParticles(particles)) continue
    const spelling = spaced.get(prefix + key.slice(0, -cut))
    if (spelling) return { spelling, particles }
  }
  return null
}

interface Match {
  /** The index of its last word. */
  end: number
  from: number
  to: number
  replacement: string
}

/** At each word, the longest run of joined words that is a term becomes that
 *  term; failing that, the word alone when it is a near miss of one. */
function spellRuns(
  text: string,
  words: readonly { from: number; to: number; key: string }[],
  dictionary: Dictionary,
  nearMisses: readonly (Spelling | undefined)[] | null
): string {
  const { spaced, longestKey } = dictionary
  const spans = (pattern: RegExp) =>
    [...text.matchAll(pattern)].map((match) => ({
      from: match.index,
      to: match.index + match[0].length,
    }))
  const addresses = spans(ADDRESS_RE)
  const code = spans(CODE_SPAN_RE)
  let cursor = 0

  const place = (
    start: number,
    end: number,
    spelling: Spelling,
    particles: string
  ): Match | null => {
    const { word, lead, trail, needsLead } = spelling
    let from = words[start].from
    let to = words[end].to
    const hasLead =
      lead !== "" &&
      from - lead.length >= cursor &&
      text.slice(from - lead.length, from) === lead
    if (hasLead) from -= lead.length
    else if (needsLead) return null
    if (trail && !particles) {
      // The marks may have been made full-width since.
      const after = text.slice(to, to + trail.length)
      if (after.normalize("NFKC") === trail) to += trail.length
    }
    const splitsAddress = addresses.some(
      (address) =>
        from < address.to &&
        to > address.from &&
        !(from <= address.from && to >= address.to)
    )
    if (splitsAddress) return null
    if (code.some((span) => from < span.to && to > span.from)) return null
    return { end, from, to, replacement: word + particles }
  }

  let out = ""
  for (let start = 0; start < words.length; ) {
    let match: Match | null = null
    let prefix = ""
    let apostrophe = false
    const limit = Math.min(words.length, start + MAX_WORDS_PER_TERM)
    for (let end = start; end < limit; end++) {
      if (end > start) {
        const gap = text.slice(words[end - 1].to, words[end].from)
        if (!JOINING_GAP_RE.test(gap)) break
        apostrophe ||= APOSTROPHE_RE.test(gap)
      }
      const key = prefix + words[end].key
      const exact = spaced.get(key)
      const found = exact
        ? { spelling: exact, particles: "" }
        : termBeforeParticles(spaced, prefix, words[end].key)
      if (found && (!apostrophe || found.spelling.apostrophe)) {
        match = place(start, end, found.spelling, found.particles) ?? match
      }
      if (key.length > longestKey) break
      prefix = key
    }
    // Only a single word: words run together sound like terms ("is to" and
    // "Istio").
    const nearMiss = match ? undefined : nearMisses?.[start]
    if (nearMiss) match = place(start, start, nearMiss, "")
    if (!match) {
      start++
      continue
    }
    out += text.slice(cursor, match.from) + match.replacement
    cursor = match.to
    start = match.end + 1
  }
  return out + text.slice(cursor)
}

/** Whether the Latin words of `text` are English; `null`: judge by them. */
function latinIsEnglish(text: string, language: string | null): boolean | null {
  if (language === "en" || NON_LATIN_LETTER_RE.test(text)) return true
  return language === null || NON_LATIN_LANGUAGES.has(language) ? null : false
}

export async function spellTerms(
  text: string,
  { terms, language, convert, loadCommonWords }: TermOptions
): Promise<string> {
  if (terms.length === 0) return text
  const dictionary = buildDictionary(terms, convert)
  const { spaced, unspaced, unspacedRe } = dictionary
  const spelled = unspacedRe
    ? text.replace(
        unspacedRe,
        (match) => unspaced.get(unspacedKey(match)) ?? match
      )
    : text
  if (spaced.size === 0) return spelled

  const words = [...spelled.matchAll(WORD_RE)].map((match) => ({
    from: match.index,
    to: match.index + match[0].length,
    key: spacedKey(match[0]),
  }))
  // Without the common words the exact spellings are still worth writing.
  const nearMisses = await findNearMisses(
    words.map(({ key }) => key),
    dictionary.terms,
    latinIsEnglish(spelled, language),
    loadCommonWords
  ).catch(() => null)
  return spellRuns(spelled, words, dictionary, nearMisses)
}
