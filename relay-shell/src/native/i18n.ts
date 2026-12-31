/**
 * The launcher's strings: a dictionary of its own beside the Shell's (the
 * Shell's bundle does not carry them), with the Shell's languages and
 * language picking. English is the reference: every other language must
 * have exactly its keys (checked by the type below and by a test).
 */
import { format, isRtl, type Locale } from "../i18n/index.ts"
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

export type NativeKey = keyof typeof en
export type NativeMessages = Record<NativeKey, string>
export type T = (key: NativeKey, vars?: Record<string, string>) => string

export const NATIVE_MESSAGES: Record<Locale, NativeMessages> = {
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

export function nativeTranslator(locale: Locale): T {
  const messages = NATIVE_MESSAGES[locale]
  return (key, vars) => format(messages[key] ?? NATIVE_MESSAGES.en[key], vars)
}

/** Sets the document's language and direction. */
export function applyLocale(doc: Document, locale: Locale): void {
  doc.documentElement.lang = locale
  doc.documentElement.dir = isRtl(locale) ? "rtl" : "ltr"
}
