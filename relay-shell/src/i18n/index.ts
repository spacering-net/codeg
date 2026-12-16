/**
 * The Shell's own strings. The Shell is tiny and runs before any App code,
 * so it carries a flat dictionary per language instead of the App's
 * catalogue. English is the reference: every other language must have
 * exactly its keys (checked by the type below and by a test).
 */
import ar from "./locales/ar.json"
import de from "./locales/de.json"
import en from "./locales/en.json"
import es from "./locales/es.json"
import fr from "./locales/fr.json"
import ja from "./locales/ja.json"
import ko from "./locales/ko.json"
import pt from "./locales/pt.json"
import zhCN from "./locales/zh-CN.json"
import zhTW from "./locales/zh-TW.json"

export type MessageKey = keyof typeof en
export type Messages = Record<MessageKey, string>

export const LOCALES = [
  "en",
  "zh-CN",
  "zh-TW",
  "ja",
  "ko",
  "es",
  "de",
  "fr",
  "pt",
  "ar",
] as const

export type Locale = (typeof LOCALES)[number]

export const MESSAGES: Record<Locale, Messages> = {
  en,
  "zh-CN": zhCN,
  "zh-TW": zhTW,
  ja,
  ko,
  es,
  de,
  fr,
  pt,
  ar,
}

const TRADITIONAL_CHINESE = /^zh-(?:tw|hk|mo|hant)(?:-|$)|^zh-[a-z]+-hant/

/** The first supported language of the user's list, else English. */
export function pickLocale(languages: readonly string[]): Locale {
  for (const tag of languages) {
    const lower = tag.toLowerCase()
    if (lower === "zh" || lower.startsWith("zh-")) {
      return TRADITIONAL_CHINESE.test(lower) ? "zh-TW" : "zh-CN"
    }
    const base = lower.split("-")[0]
    const match = LOCALES.find((l) => l === base)
    if (match) return match
  }
  return "en"
}

export function isRtl(locale: Locale): boolean {
  return locale === "ar"
}

export type Translate = (
  key: MessageKey,
  vars?: Record<string, string>
) => string

/** `{name}` placeholders are replaced by `vars.name`. */
export function format(
  template: string,
  vars: Record<string, string> = {}
): string {
  return template.replace(/\{(\w+)\}/g, (whole: string, name: string) => {
    return Object.hasOwn(vars, name) ? vars[name] : whole
  })
}

export function translator(locale: Locale): Translate {
  const messages = MESSAGES[locale]
  return (key, vars) => format(messages[key] ?? MESSAGES.en[key], vars)
}

/** The browser's preferred languages, most preferred first. */
export function browserLanguages(): string[] {
  if (typeof navigator === "undefined") return []
  if (Array.isArray(navigator.languages) && navigator.languages.length > 0) {
    return [...navigator.languages]
  }
  return navigator.language ? [navigator.language] : []
}
