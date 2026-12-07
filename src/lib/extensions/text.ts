"use client"

/**
 * An extension's own text (`{locale: text}` in its manifest) in the current
 * language. Same rule as `codeg_extension::text::LocalizedText::resolve`: the
 * current locale, else `en`, else the first entry. Locales compare ignoring
 * ASCII case and `_` vs `-` (`locale_eq`), so `zh-CN`, `zh_cn` and `ZH-cn`
 * are one locale (plan deltas D42).
 *
 * Extension text is untrusted: render it as text only.
 */

import { useCallback } from "react"
import { useLocale } from "next-intl"

import type { LocalizedText } from "./types.gen"

/** `codeg_extension::text::FALLBACK_LOCALE`. */
export const FALLBACK_TEXT_LOCALE = "en"

/** Whether two locale tags name the same locale (`locale_eq`). */
export function localeEq(a: string, b: string): boolean {
  if (a.length !== b.length) return false
  const fold = (value: string) => value.replace(/_/g, "-").toLowerCase()
  return fold(a) === fold(b)
}

/** The entry for exactly `locale`, without fallback. */
export function localizedTextFor(
  text: LocalizedText | null | undefined,
  locale: string
): string | undefined {
  if (!text) return undefined
  for (const [key, value] of Object.entries(text)) {
    if (localeEq(key, locale)) return value
  }
  return undefined
}

/**
 * `text` in `locale`: that locale, else `en`, else the first entry; `""`
 * when there is no text at all.
 */
export function resolveLocalizedText(
  text: LocalizedText | null | undefined,
  locale: string
): string {
  if (!text) return ""
  const exact = localizedTextFor(text, locale)
  if (exact !== undefined) return exact
  const fallback = localizedTextFor(text, FALLBACK_TEXT_LOCALE)
  if (fallback !== undefined) return fallback
  const first = Object.values(text)[0]
  return first ?? ""
}

/** A resolver for the window's current language (next-intl's `useLocale()`). */
export function useExtensionText(): (
  text: LocalizedText | null | undefined
) => string {
  const locale = useLocale()
  return useCallback(
    (text: LocalizedText | null | undefined) =>
      resolveLocalizedText(text, locale),
    [locale]
  )
}
