"use client"

/**
 * The interface font's file for iframe panels (`FrameTheme.font`). A panel
 * is a sandboxed document that cannot load Codeg's own font files, so when
 * the interface font is one Codeg bundles (an `@font-face` in Codeg's
 * stylesheets), its Latin file is fetched once per window and sent as a
 * data URL. System and user-installed fonts have no `@font-face` here: the
 * panel has those already, and gets no `font`.
 */

import { useEffect, useState } from "react"

import type { FrameFont } from "@/lib/extensions/types.gen"

/** Larger font files are not sent. */
export const MAX_FRAME_FONT_BYTES = 512 * 1024

/** `CSSRule.FONT_FACE_RULE`. */
const FONT_FACE_RULE = 5

/** The first family of a `font-family` list, unquoted. */
export function firstFontFamily(stack: string | undefined): string | null {
  const first = stack?.split(",")[0]?.trim() ?? ""
  const family = first.replace(/^(["'])(.*)\1$/, "$2").trim()
  return family === "" ? null : family
}

/** Whether a `unicode-range` value (empty: all) covers Basic Latin. */
function coversBasicLatin(range: string): boolean {
  if (range.trim() === "") return true
  return range.split(",").some((part) => {
    const match = /^u\+([0-9a-f?]+)(?:-([0-9a-f]+))?$/i.exec(part.trim())
    if (!match) return false
    const start = parseInt(match[1].replace(/\?/g, "0"), 16)
    const end = match[2]
      ? parseInt(match[2], 16)
      : parseInt(match[1].replace(/\?/g, "f"), 16)
    return start <= 0x20 && end >= 0x7e
  })
}

/** The first woff2 `url(…)` of an `@font-face` `src`. */
function woff2Url(src: string): string | null {
  for (const entry of src.split(/,(?![^(]*\))/)) {
    const match = /url\(\s*(["']?)(.*?)\1\s*\)/.exec(entry)
    if (match && /woff2/i.test(entry)) return match[2]
  }
  return null
}

function rulesOf(container: {
  cssRules: CSSRuleList
}): Iterable<CSSRule> | null {
  try {
    return Array.from(container.cssRules)
  } catch {
    // Another origin's stylesheet.
    return null
  }
}

/**
 * `raw` resolved against `base` when it is one of Codeg's own font files
 * (same origin, under the build's media folder); `null` otherwise — a font
 * from Custom CSS or another site is not passed on, and an address that does
 * not parse is skipped.
 */
function bundledFontUrl(raw: string | null, base: string): string | null {
  if (!raw) return null
  let url: URL
  try {
    url = new URL(raw, base)
  } catch {
    return null
  }
  // Protocol and host rather than `origin`: a custom scheme (`tauri:`) has
  // an opaque origin.
  const own =
    url.protocol === location.protocol &&
    url.host === location.host &&
    url.pathname.startsWith(BUNDLED_FONT_PATH)
  return own ? url.href : null
}

/** A WOFF2 file starts with its signature, `wOF2`. */
function isWoff2(bytes: Uint8Array): boolean {
  return (
    bytes.length > 4 &&
    bytes[0] === 0x77 &&
    bytes[1] === 0x4f &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x32
  )
}

/** Where Codeg's build puts the bundled fonts' files. */
const BUNDLED_FONT_PATH = "/_next/static/media/"

/**
 * The response's body, or `null` once it passes `limit` bytes (the rest is
 * not read).
 */
async function readCapped(
  response: Response,
  limit: number
): Promise<Uint8Array | null> {
  const declared = Number(response.headers.get("content-length"))
  if (declared > limit || !response.body) {
    void response.body?.cancel()
    return null
  }
  const reader = response.body.getReader()
  const chunks: Uint8Array[] = []
  let size = 0
  for (;;) {
    const { done, value } = await reader.read()
    if (done) break
    size += value.length
    if (size > limit) {
      void reader.cancel()
      return null
    }
    chunks.push(value)
  }
  const bytes = new Uint8Array(size)
  let at = 0
  for (const chunk of chunks) {
    bytes.set(chunk, at)
    at += chunk.length
  }
  return bytes
}

function findIn(
  rules: Iterable<CSSRule>,
  family: string,
  base: string
): string | null {
  for (const rule of rules) {
    if (rule.type === FONT_FACE_RULE) {
      const style = (rule as CSSFontFaceRule).style
      const fontStyle = style.getPropertyValue("font-style").trim()
      if (
        firstFontFamily(style.getPropertyValue("font-family")) === family &&
        (fontStyle === "" || fontStyle === "normal") &&
        coversBasicLatin(style.getPropertyValue("unicode-range"))
      ) {
        const url = bundledFontUrl(
          woff2Url(style.getPropertyValue("src")),
          base
        )
        if (url) return url
      }
    } else if ("cssRules" in rule) {
      const nested = rulesOf(rule as CSSGroupingRule)
      const found = nested && findIn(nested, family, base)
      if (found) return found
    }
  }
  return null
}

/**
 * The woff2 file of the `@font-face` for `family` that covers Basic Latin
 * in normal style, as an absolute URL, if Codeg's stylesheets have one.
 */
export function findFontFileUrl(
  family: string,
  sheets: Iterable<CSSStyleSheet> = document.styleSheets
): string | null {
  for (const sheet of sheets) {
    const rules = rulesOf(sheet)
    const found = rules && findIn(rules, family, sheet.href ?? document.baseURI)
    if (found) return found
  }
  return null
}

function toBase64(bytes: Uint8Array): string {
  let binary = ""
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  }
  return btoa(binary)
}

/** Per family, fetched once per window. */
const fonts = new Map<string, Promise<FrameFont | null>>()

/**
 * `family`'s file as a {@link FrameFont}, or `null` when Codeg has no
 * `@font-face` for it, the file is over {@link MAX_FRAME_FONT_BYTES}, or it
 * cannot be read.
 */
export function loadFrameFont(family: string): Promise<FrameFont | null> {
  const cached = fonts.get(family)
  if (cached) return cached
  const url = findFontFileUrl(family)
  // Not one of Codeg's fonts (or its stylesheet is not there yet): ask
  // again next time.
  if (url === null) return Promise.resolve(null)
  const loading = (async (): Promise<FrameFont | null> => {
    try {
      // Codeg's own files are not redirected; one that is is not passed on.
      const response = await fetch(url, { redirect: "error" })
      if (!response.ok) return null
      const bytes = await readCapped(response, MAX_FRAME_FONT_BYTES)
      // A missing file is answered with the app's page by Codeg's server.
      if (!bytes || !isWoff2(bytes)) return null
      return { family, data: `data:font/woff2;base64,${toBase64(bytes)}` }
    } catch {
      return null
    }
  })()
  fonts.set(family, loading)
  return loading
}

/** Forgets the fetched fonts (tests). */
export function clearFrameFonts(): void {
  fonts.clear()
}

/**
 * The file of the interface font `fontSans` (a `--font-sans` value) names
 * first, once it is read; `null` until then, and for fonts Codeg does not
 * bundle.
 */
export function useFrameFont(fontSans: string | undefined): FrameFont | null {
  const family = firstFontFamily(fontSans)
  const [loaded, setLoaded] = useState<{
    family: string
    font: FrameFont | null
  } | null>(null)
  useEffect(() => {
    if (family === null) return
    let current = true
    void loadFrameFont(family).then((font) => {
      if (current) setLoaded({ family, font })
    })
    return () => {
      current = false
    }
  }, [family])
  return loaded !== null && loaded.family === family ? loaded.font : null
}
