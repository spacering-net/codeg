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
import ru from "./locales/ru.json"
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
  "ru",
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
  ru,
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
  // Not `Object.hasOwn` (Chromium 93): the mobile launcher formats its
  // "update the WebView" screen on WebViews older than that.
  return template.replace(/\{(\w+)\}/g, (whole: string, name: string) => {
    return Object.prototype.hasOwnProperty.call(vars, name) ? vars[name] : whole
  })
}

/** `tag` when it names one of the Shell's languages exactly (case aside). */
export function supportedLocale(tag: unknown): Locale | null {
  if (typeof tag !== "string") return null
  const lower = tag.toLowerCase()
  return LOCALES.find((l) => l.toLowerCase() === lower) ?? null
}

/** Where the language Codeg's App last used here is kept. */
const LOCALE_KEY = "codeg-relay:locale"

/** The language Codeg's App last used on this page, if any. */
export function storedLocale(): Locale | null {
  try {
    return supportedLocale(localStorage.getItem(LOCALE_KEY))
  } catch {
    return null
  }
}

let active: Locale = "en"

export function activeLocale(): Locale {
  return active
}

/**
 * Shows the Shell in `locale` from its next screen on; `remember` keeps it
 * for the next start (it is the language Codeg itself is shown in).
 */
export function setActiveLocale(locale: Locale, remember: boolean): void {
  active = locale
  if (typeof document !== "undefined") {
    document.documentElement.lang = locale
    document.documentElement.dir = isRtl(locale) ? "rtl" : "ltr"
  }
  if (!remember) return
  try {
    localStorage.setItem(LOCALE_KEY, locale)
  } catch {
    // Storage refused: the next start goes by the browser's languages.
  }
}

/** Translates in the active language, following it when it changes. */
export const activeTranslator: Translate = (key, vars) =>
  translator(active)(key, vars)

/**
 * The language a pairing link names (`?hl=`, the one Codeg is shown in on
 * the computer), removed from the address; null when there is none.
 */
export function takeLinkLocale(
  loc: Pick<Location, "search" | "pathname" | "hash">,
  hist: Pick<History, "replaceState" | "state">
): Locale | null {
  if (!loc.search) return null
  const params = new URLSearchParams(loc.search)
  if (!params.has("hl")) return null
  const locale = supportedLocale(params.get("hl"))
  params.delete("hl")
  const rest = params.toString()
  hist.replaceState(
    hist.state,
    "",
    loc.pathname + (rest ? `?${rest}` : "") + loc.hash
  )
  return locale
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
