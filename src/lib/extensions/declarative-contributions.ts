/**
 * The four declarative contributions wired into Codeg's own features (plan
 * §1, §3.2; deltas D48, D50, D78): interface themes, terminal color schemes,
 * quick messages and automation templates. Pure logic plus the few small
 * hooks the existing components call; the data comes only from
 * `extensions-store`'s selectors, keyed `ext:<instance>:<id>`.
 *
 * - Off switch: everything here reads the store's `enabled` mirror (deltas
 *   D83), so with the "Experimental: Extensions" switch off nothing is
 *   offered and nothing applies.
 * - Nothing is written to the database. The two choices (interface theme,
 *   terminal colors) live in this machine's `localStorage` only (D78), and
 *   a choice whose extension is away falls back to the default while the
 *   choice itself is kept, so the theme comes back with the extension.
 * - Theme values are checked again here with the manifest's strict literal
 *   syntax (`codeg_extension::manifest::theme`) before they reach a CSS
 *   custom property or xterm: a color or a length, nothing else.
 */

import { useEffect, useMemo, useState, useSyncExternalStore } from "react"

import {
  EXTENSION_THEME_FUNCTION_SOURCE,
  EXTENSION_THEME_HEX_SOURCE,
  EXTENSION_THEME_RADIUS_SOURCE,
  EXTENSION_THEME_VALUE_MAX_LEN,
  STORAGE_KEY_EXTENSION_THEME,
  STORAGE_KEY_EXTENSION_THEME_CACHE,
  STORAGE_KEY_TERMINAL_COLORS,
} from "@/lib/appearance-script"
import {
  CUSTOM_THEME_TOKENS,
  isCustomThemeToken,
  sanitizeCustomTheme,
  toHexColor,
  type CustomTheme,
  type TokenOverrides,
} from "@/lib/custom-style"
import { sanitizeThemeDecor, type ThemeDecor } from "@/lib/theme-decor"
import {
  getExtensionsEnabled,
  isExtensionsSwitchKnown,
  watchExtensionsEnabled,
} from "@/lib/extensions/experimental"
import {
  formatExtensionKey,
  isExtensionKey,
  parseExtensionKey,
} from "@/lib/extensions/ids"
import { resolveLocalizedText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
  TerminalThemeContribution,
  ThemeContribution,
} from "@/lib/extensions/types.gen"
import type { QuickMessage } from "@/lib/types"
import {
  selectQuickMessages,
  selectTerminalThemes,
  selectThemes,
  useExtensionsStore,
  type ExtensionsState,
} from "@/stores/extensions-store"

/** The store fields the lookups below read. */
export type ExtensionsView = Pick<
  ExtensionsState,
  "enabled" | "phase" | "generation" | "extensions"
>

/** The store fields a list of offered items reads. */
export type OfferedView = Pick<ExtensionsState, "enabled" | "extensions">

function hasOwn(target: object, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(target, key)
}

function readStorage(key: string): string | null {
  if (typeof window === "undefined") return null
  try {
    return window.localStorage.getItem(key)
  } catch {
    return null
  }
}

/** Write or remove one key, local only (never mirrored to the config sync,
 *  like `persistLocalOnly` in AppearanceProvider). */
function writeStorage(key: string, value: string | null): boolean {
  if (typeof window === "undefined") return false
  try {
    if (value === null) window.localStorage.removeItem(key)
    else window.localStorage.setItem(key, value)
    return true
  } catch {
    // Private mode / storage disabled: the choice holds for this session.
    return false
  }
}

/** One contribution by its `ext:<instance>:<id>` key, or `null`. */
function findContribution<T extends { id: string }>(
  extensions: ReadonlyMap<InstanceId, ExtensionContributions>,
  key: string,
  pick: (extension: ExtensionContributions) => readonly T[]
): T | null {
  const parts = parseExtensionKey(key)
  if (!parts) return null
  const extension = extensions.get(parts.instance)
  if (!extension) return null
  return (
    pick(extension).find(
      (contribution) =>
        formatExtensionKey(extension.instance, contribution.id) === key
    ) ?? null
  )
}

// ---------------------------------------------------------------------------
// Value rules (`codeg_extension::manifest::theme`, checked again here)
// ---------------------------------------------------------------------------

const HEX_COLOR_RE = new RegExp(EXTENSION_THEME_HEX_SOURCE)
const FUNCTION_COLOR_RE = new RegExp(EXTENSION_THEME_FUNCTION_SOURCE)
const RADIUS_RE = new RegExp(EXTENSION_THEME_RADIUS_SOURCE)
const HAS_DIGIT_RE = /[0-9]/

/** Whether `value` is `#rgb`, `#rrggbb` or `#rrggbbaa`. */
export function isExtensionHexColor(value: unknown): value is string {
  return typeof value === "string" && HEX_COLOR_RE.test(value)
}

/**
 * Whether `value` is a valid extension theme value for `token`: `radius` a
 * length like `0.625rem` or `10px`; every other token a hex color or
 * `rgb()`, `hsl()`, `oklch()` holding numbers only. At most 64 characters.
 */
export function isExtensionThemeValue(
  token: string,
  value: unknown
): value is string {
  if (typeof value !== "string") return false
  if (value.length > EXTENSION_THEME_VALUE_MAX_LEN) return false
  if (!isCustomThemeToken(token)) return false
  if (token === "radius") return RADIUS_RE.test(value)
  return (
    HEX_COLOR_RE.test(value) ||
    (FUNCTION_COLOR_RE.test(value) && HAS_DIGIT_RE.test(value))
  )
}

/** The strictly valid tokens of one set, in `CUSTOM_THEME_TOKENS` order. */
function strictTokens(tokens: unknown): TokenOverrides {
  const out: TokenOverrides = {}
  if (!tokens || typeof tokens !== "object") return out
  const record = tokens as Record<string, unknown>
  for (const token of CUSTOM_THEME_TOKENS) {
    if (!hasOwn(record, token)) continue
    const value = record[token]
    if (isExtensionThemeValue(token, value)) out[token] = value
  }
  return out
}

/** An extension theme's token values, light and dark, checked twice: the
 *  manifest's literal syntax, then `sanitizeCustomTheme` like a user's own. */
export function themeContributionTokens(theme: ThemeContribution): CustomTheme {
  return sanitizeCustomTheme({
    light: strictTokens(theme.light),
    dark: strictTokens(theme.dark),
  })
}

/** Which modes an extension theme styles: any checked token, or a decor. */
export function themeContributionStyles(theme: ThemeContribution): {
  light: boolean
  dark: boolean
} {
  const tokens = themeContributionTokens(theme)
  return {
    light: Object.keys(tokens.light).length > 0 || Boolean(theme.decor?.light),
    dark: Object.keys(tokens.dark).length > 0 || Boolean(theme.decor?.dark),
  }
}

/**
 * The one set of overrides `applyTokenOverrides` gets: the extension theme,
 * then the user's own custom tokens on top (deltas D78). Either side alone
 * is returned as is.
 */
export function mergeTokenOverrides(
  extension: TokenOverrides,
  own: TokenOverrides
): TokenOverrides {
  if (Object.keys(extension).length === 0) return own
  if (Object.keys(own).length === 0) return extension
  return { ...extension, ...own }
}

// ---------------------------------------------------------------------------
// Interface themes (D48)
// ---------------------------------------------------------------------------

/** An extension theme in the appearance settings. */
export interface ExtensionThemeChoice {
  /** `ext:<instance>:<id>`. */
  key: string
  /** The theme's title in the current language. */
  title: string
  /** Its extension's title in the current language. */
  extensionTitle: string
  /** The theme's `primary` per mode, checked, for the picker's swatch. */
  swatch: { light: string | null; dark: string | null }
  /** Which modes it styles; in the other, Codeg's own colors stay. */
  styles: { light: boolean; dark: boolean }
}

/** The interface themes extensions offer now; none while the switch is off. */
export function offeredThemes(
  state: OfferedView,
  locale: string
): ExtensionThemeChoice[] {
  if (!state.enabled) return []
  return selectThemes(state.extensions).map(
    ({ key, extension, contribution }): ExtensionThemeChoice => {
      const tokens = themeContributionTokens(contribution)
      return {
        key,
        title: resolveLocalizedText(contribution.title, locale),
        extensionTitle: resolveLocalizedText(extension.title, locale),
        swatch: {
          light: tokens.light.primary ?? null,
          dark: tokens.dark.primary ?? null,
        },
        styles: themeContributionStyles(contribution),
      }
    }
  )
}

/**
 * The extension theme in effect among `choices`: the chosen one while its
 * extension offers it; `null` when none is chosen or its extension is away
 * (the built-in preset applies then). The appearance settings name it as the
 * current color.
 */
export function shownExtensionTheme(
  choices: readonly ExtensionThemeChoice[],
  chosen: string | null
): ExtensionThemeChoice | null {
  if (chosen === null) return null
  return choices.find((choice) => choice.key === chosen) ?? null
}

/** The chosen theme's checked values, as the first-paint cache holds them. */
export interface ExtensionThemeCacheEntry {
  /** The choice they belong to: `ext:<instance>:<id>`. */
  key: string
  light: TokenOverrides
  dark: TokenOverrides
  /** Not for the first frame: applied once the provider mounts, before the
   *  extensions have been read. */
  decor?: ThemeDecor
}

/** The first-paint cache's share for this window's backend: `local`, or
 *  `remote:<id>` for a window on a remote connection. The query parameter
 *  is the one `RemoteConnectionGate` reads; the inline script in
 *  `appearance-script.ts` computes the same — keep the two in sync. */
export function extensionCacheScope(search: string): string {
  try {
    const remote = new URLSearchParams(search).get("remoteConnectionId")
    return remote ? `remote:${remote}` : "local"
  } catch {
    return "local"
  }
}

function currentExtensionCacheScope(): string {
  return typeof window === "undefined"
    ? "local"
    : extensionCacheScope(window.location.search)
}

function parseCacheEntry(value: unknown): ExtensionThemeCacheEntry | null {
  if (!value || typeof value !== "object") return null
  const entry = value as Record<string, unknown>
  if (typeof entry.key !== "string" || !isExtensionKey(entry.key)) return null
  const tokens = sanitizeCustomTheme({
    light: strictTokens(entry.light),
    dark: strictTokens(entry.dark),
  })
  const decor = sanitizeThemeDecor(entry.decor)
  return {
    key: entry.key,
    light: tokens.light,
    dark: tokens.dark,
    ...(decor && { decor }),
  }
}

function parseCacheRecord(raw: string | null): Record<string, unknown> {
  if (!raw) return {}
  try {
    const parsed: unknown = JSON.parse(raw)
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {}
  } catch {
    return {}
  }
}

function cacheEntryOf(
  raw: string | null,
  scope: string
): ExtensionThemeCacheEntry | null {
  const record = parseCacheRecord(raw)
  return hasOwn(record, scope) ? parseCacheEntry(record[scope]) : null
}

/** This scope's cached theme, or `null`. */
export function readExtensionThemeCache(
  scope: string
): ExtensionThemeCacheEntry | null {
  return cacheEntryOf(readStorage(STORAGE_KEY_EXTENSION_THEME_CACHE), scope)
}

const cacheListeners = new Set<() => void>()
const themeChoiceListeners = new Set<() => void>()

function notify(listeners: Set<() => void>): void {
  for (const listener of [...listeners]) listener()
}

/** Hear `key` change in this window (`listeners`) and in other windows (the
 *  `storage` event; `key === null` is a `clear()`). */
function subscribeKey(
  key: string,
  listeners: Set<() => void>,
  listener: () => void
): () => void {
  listeners.add(listener)
  const onStorage = (event: StorageEvent) => {
    if (event.key === key || event.key === null) listener()
  }
  if (typeof window !== "undefined") {
    window.addEventListener("storage", onStorage)
  }
  return () => {
    listeners.delete(listener)
    if (typeof window !== "undefined") {
      window.removeEventListener("storage", onStorage)
    }
  }
}

/**
 * Set (or with `null` clear) this scope's cached theme. Writes only when it
 * differs from what is stored, so windows agreeing on it write nothing.
 * Answers whether it wrote.
 */
export function writeExtensionThemeCache(
  scope: string,
  entry: ExtensionThemeCacheEntry | null
): boolean {
  const record = parseCacheRecord(
    readStorage(STORAGE_KEY_EXTENSION_THEME_CACHE)
  )
  const had = hasOwn(record, scope)
  if (entry === null) {
    if (!had) return false
    delete record[scope]
  } else {
    if (had && JSON.stringify(record[scope]) === JSON.stringify(entry)) {
      return false
    }
    record[scope] = entry
  }
  const written = writeStorage(
    STORAGE_KEY_EXTENSION_THEME_CACHE,
    Object.keys(record).length === 0 ? null : JSON.stringify(record)
  )
  if (written) notify(cacheListeners)
  return written
}

/** The chosen extension theme's key, or `null` (built-in themes only). */
export function readExtensionThemeChoice(): string | null {
  const raw = readStorage(STORAGE_KEY_EXTENSION_THEME)
  return raw && isExtensionKey(raw) ? raw : null
}

/** Choose an extension theme (`null`: none). This machine only (D78). */
export function setExtensionThemeChoice(key: string | null): void {
  const next = key !== null && isExtensionKey(key) ? key : null
  if (readExtensionThemeChoice() === next) return
  writeStorage(STORAGE_KEY_EXTENSION_THEME, next)
  notify(themeChoiceListeners)
}

function subscribeExtensionThemeChoice(listener: () => void): () => void {
  return subscribeKey(
    STORAGE_KEY_EXTENSION_THEME,
    themeChoiceListeners,
    listener
  )
}

function subscribeExtensionThemeCache(listener: () => void): () => void {
  return subscribeKey(
    STORAGE_KEY_EXTENSION_THEME_CACHE,
    cacheListeners,
    listener
  )
}

function readCacheRaw(): string | null {
  return readStorage(STORAGE_KEY_EXTENSION_THEME_CACHE)
}

/**
 * Whether the store's contributions are this window's answer for a choice:
 * a snapshot was applied while the switch is on (or the backend has no
 * extension commands), or the switch is off (`switchedOff`: read as off,
 * or turned off while this window watched). Before that a choice is
 * neither present nor away, and the first-paint cache stands.
 */
export function contributionsSettled(
  state: Pick<ExtensionsState, "enabled" | "phase" | "generation">,
  switchedOff: boolean
): boolean {
  if (state.enabled) {
    return (
      state.phase === "ready" ||
      state.phase === "unsupported" ||
      state.generation !== null
    )
  }
  return switchedOff
}

/** The switch has been read in this window and is off. */
function readSwitchOff(): boolean {
  return isExtensionsSwitchKnown() && !getExtensionsEnabled()
}

const LOOKUP_PENDING = "pending"
const LOOKUP_ABSENT = "absent"

/**
 * The chosen theme as of `state`, as a string (`pending`, `absent`, or the
 * entry's JSON), so what is derived from it only changes when the answer
 * does.
 */
export function lookupExtensionTheme(
  state: ExtensionsView,
  choice: string | null,
  switchedOff: boolean
): string {
  if (choice === null) return LOOKUP_ABSENT
  if (!contributionsSettled(state, switchedOff)) return LOOKUP_PENDING
  if (!state.enabled) return LOOKUP_ABSENT
  const theme = findContribution(state.extensions, choice, (extension) =>
    extension.themes.map((theme) => ({
      ...theme,
      drawings: extension.drawings,
    }))
  )
  if (!theme) return LOOKUP_ABSENT
  const tokens = themeContributionTokens(theme)
  const entry: ExtensionThemeCacheEntry = {
    key: choice,
    light: tokens.light,
    dark: tokens.dark,
    // Checked where the lookup is read (`parseCacheEntry`).
    ...(theme.decor && { decor: withDrawings(theme.decor, theme.drawings) }),
  }
  return JSON.stringify(entry)
}

/** A manifest's decor with its drawings instead of the files they are in. One
 *  that could not be read is left out, and refused as an unknown name. */
function withDrawings(
  decor: NonNullable<ThemeContribution["decor"]>,
  drawings: ExtensionContributions["drawings"]
): ThemeDecor {
  if (!decor.art) return decor as ThemeDecor
  const art = Object.entries(decor.art).map(([name, file]) => [
    name,
    drawings?.[file],
  ])
  return { ...decor, art: Object.fromEntries(art) } as ThemeDecor
}

/** {@link lookupExtensionTheme}'s answer, read. */
export type ExtensionThemeResolution =
  | { settled: false }
  | { settled: true; entry: ExtensionThemeCacheEntry | null }

export function readExtensionThemeLookup(
  lookup: string
): ExtensionThemeResolution {
  if (lookup === LOOKUP_PENDING) return { settled: false }
  if (lookup === LOOKUP_ABSENT) return { settled: true, entry: null }
  try {
    return { settled: true, entry: parseCacheEntry(JSON.parse(lookup)) }
  } catch {
    return { settled: true, entry: null }
  }
}

/** A theme as it is applied: its token values, and its decor if it has one. */
export type AppliedExtensionTheme = CustomTheme & { decor?: ThemeDecor }

function appliedTheme(entry: ExtensionThemeCacheEntry): AppliedExtensionTheme {
  const { light, dark, decor } = entry
  return { light, dark, ...(decor && { decor }) }
}

/**
 * The token values to apply for a choice: the store's answer once settled
 * (`null` when the extension or its theme is away: the default theme), the
 * first-paint cache before that.
 */
export function extensionThemeToApply(
  resolution: ExtensionThemeResolution,
  choice: string | null,
  cached: ExtensionThemeCacheEntry | null
): AppliedExtensionTheme | null {
  if (resolution.settled) {
    return resolution.entry ? appliedTheme(resolution.entry) : null
  }
  if (choice === null || !cached || cached.key !== choice) return null
  return appliedTheme(cached)
}

/** What AppearanceProvider needs of the extension theme. */
export interface ExtensionThemeState {
  /** The chosen key (kept while its extension is away), or `null`. */
  choice: string | null
  setChoice: (key: string | null) => void
  /** The values to merge under the user's own tokens, with the theme's
   *  decor, or `null`: none. */
  tokens: AppliedExtensionTheme | null
}

/**
 * The extension theme for AppearanceProvider: follows the choice and the
 * first-paint cache across windows (`storage` events), resolves the choice
 * against the store, and keeps this backend's cache share in step once the
 * answer is settled (written only when this window's own inputs change, so
 * windows never echo each other's writes).
 */
export function useExtensionTheme(): ExtensionThemeState {
  // Initial values straight from storage (not `useSyncExternalStore`'s
  // server snapshot): the provider hydrates, and a first commit that saw
  // "no choice" would settle it as away and drop the cache the first frame
  // just painted.
  const [scope] = useState(currentExtensionCacheScope)
  const [choice, setChoiceState] = useState(readExtensionThemeChoice)
  const [cacheRaw, setCacheRaw] = useState(readCacheRaw)
  useEffect(() => {
    const offChoice = subscribeExtensionThemeChoice(() =>
      setChoiceState(readExtensionThemeChoice())
    )
    const offCache = subscribeExtensionThemeCache(() =>
      setCacheRaw(readCacheRaw())
    )
    return () => {
      offChoice()
      offCache()
    }
  }, [])
  // The switch read as off (at startup too, when the store never changes:
  // it starts off) or going off in this window settles every choice as
  // away. Watched without starting a read: this provider sits outside the
  // remote-connection gate, so the in-gate readers (ExtensionsSync, the
  // settings switch) do the reading.
  const [switchOff, setSwitchOff] = useState(readSwitchOff)
  const [turnedOff, setTurnedOff] = useState(false)
  useEffect(() => {
    // `watchExtensionsEnabled` is the switch's subscription without
    // `ensureWired`/`ensureLoaded`.
    const offSwitch = watchExtensionsEnabled(() =>
      setSwitchOff(readSwitchOff())
    )
    const offStore = useExtensionsStore.subscribe((state, previous) => {
      if (state.enabled) setTurnedOff(false)
      else if (previous.enabled) setTurnedOff(true)
    })
    return () => {
      offSwitch()
      offStore()
    }
  }, [])
  const switchedOff = switchOff || turnedOff
  // The fields the lookup reads, each a stable reference across the live
  // pushes (panels, status bar, badges): the lookup runs when one of them
  // changes, not inside a selector on every store change.
  const enabled = useExtensionsStore((state) => state.enabled)
  const phase = useExtensionsStore((state) => state.phase)
  const generation = useExtensionsStore((state) => state.generation)
  const extensions = useExtensionsStore((state) => state.extensions)
  const lookup = useMemo(
    () =>
      lookupExtensionTheme(
        { enabled, phase, generation, extensions },
        choice,
        switchedOff
      ),
    [enabled, phase, generation, extensions, choice, switchedOff]
  )
  const resolution = useMemo(() => readExtensionThemeLookup(lookup), [lookup])

  useEffect(() => {
    if (!resolution.settled) return
    writeExtensionThemeCache(scope, resolution.entry)
  }, [scope, resolution])

  const tokens = useMemo(
    () =>
      extensionThemeToApply(resolution, choice, cacheEntryOf(cacheRaw, scope)),
    [resolution, choice, cacheRaw, scope]
  )
  return { choice, setChoice: setExtensionThemeChoice, tokens }
}

// ---------------------------------------------------------------------------
// Terminal color schemes (D48)
// ---------------------------------------------------------------------------

/** xterm's `ITheme` color fields (`TERMINAL_COLOR_KEYS` in `theme.rs`). */
export const TERMINAL_COLOR_KEYS = [
  "foreground",
  "background",
  "cursor",
  "cursorAccent",
  "selectionBackground",
  "selectionForeground",
  "selectionInactiveBackground",
  "scrollbarSliderBackground",
  "scrollbarSliderHoverBackground",
  "scrollbarSliderActiveBackground",
  "overviewRulerBorder",
  "black",
  "red",
  "green",
  "yellow",
  "blue",
  "magenta",
  "cyan",
  "white",
  "brightBlack",
  "brightRed",
  "brightGreen",
  "brightYellow",
  "brightBlue",
  "brightMagenta",
  "brightCyan",
  "brightWhite",
] as const

export type TerminalColorKey = (typeof TERMINAL_COLOR_KEYS)[number]

/** A scheme's colors for one mode, each one xterm parses itself. */
export type TerminalColorOverrides = Partial<Record<TerminalColorKey, string>>

/**
 * One terminal color as xterm gets it: hex only. `#rgb` and `#rrggbb` go
 * through `toHexColor` (→ `#rrggbb`); `#rrggbbaa` is kept (lower-cased):
 * xterm's own hex parser reads it, and `toHexColor` refuses translucency.
 */
export function terminalColorValue(value: unknown): string | null {
  if (!isExtensionHexColor(value)) return null
  if (value.length === 9) return value.toLowerCase()
  return toHexColor(value)
}

/** A scheme's checked colors for the mode, or `null` when it has none. */
export function extensionTerminalColors(
  scheme: TerminalThemeContribution,
  dark: boolean
): TerminalColorOverrides | null {
  const source: unknown = dark ? scheme.dark : scheme.light
  if (!source || typeof source !== "object") return null
  const record = source as Record<string, unknown>
  const out: TerminalColorOverrides = {}
  let any = false
  for (const key of TERMINAL_COLOR_KEYS) {
    if (!hasOwn(record, key)) continue
    const color = terminalColorValue(record[key])
    if (color === null) continue
    out[key] = color
    any = true
  }
  return any ? out : null
}

/** A terminal color scheme in the appearance settings. */
export interface ExtensionTerminalChoice {
  /** `ext:<instance>:<id>`. */
  key: string
  title: string
  extensionTitle: string
}

/** The terminal color schemes extensions offer now (the default, "follow
 *  the interface theme", is not one of them); none while the switch is off. */
export function offeredTerminalThemes(
  state: OfferedView,
  locale: string
): ExtensionTerminalChoice[] {
  if (!state.enabled) return []
  return selectTerminalThemes(state.extensions).map(
    ({ key, extension, contribution }): ExtensionTerminalChoice => ({
      key,
      title: resolveLocalizedText(contribution.title, locale),
      extensionTitle: resolveLocalizedText(extension.title, locale),
    })
  )
}

const terminalChoiceListeners = new Set<() => void>()

/** The chosen terminal color scheme's key, or `null`: follow the theme. */
export function readTerminalColorsChoice(): string | null {
  const raw = readStorage(STORAGE_KEY_TERMINAL_COLORS)
  return raw && isExtensionKey(raw) ? raw : null
}

/** Choose a terminal color scheme (`null`: follow the interface theme).
 *  This machine only (D78). */
export function setTerminalColorsChoice(key: string | null): void {
  const next = key !== null && isExtensionKey(key) ? key : null
  if (readTerminalColorsChoice() === next) return
  writeStorage(STORAGE_KEY_TERMINAL_COLORS, next)
  notify(terminalChoiceListeners)
}

function subscribeTerminalColorsChoice(listener: () => void): () => void {
  return subscribeKey(
    STORAGE_KEY_TERMINAL_COLORS,
    terminalChoiceListeners,
    listener
  )
}

/** {@link readTerminalColorsChoice}, kept current (settings page). */
export function useTerminalColorsChoice(): string | null {
  return useSyncExternalStore(
    subscribeTerminalColorsChoice,
    readTerminalColorsChoice,
    () => null
  )
}

/** The chosen scheme when it is contributed now and the switch is on. */
export function selectedTerminalScheme(
  state: OfferedView,
  choice: string | null
): TerminalThemeContribution | null {
  if (choice === null || !state.enabled) return null
  return findContribution(state.extensions, choice, (e) => e.terminalThemes)
}

/** The chosen scheme's colors for the mode right now, or `null`: the
 *  default (an away scheme falls back to it; the choice is kept). */
export function activeTerminalColors(
  dark: boolean
): TerminalColorOverrides | null {
  const scheme = selectedTerminalScheme(
    useExtensionsStore.getState(),
    readTerminalColorsChoice()
  )
  return scheme ? extensionTerminalColors(scheme, dark) : null
}

function terminalColorsSignature(): string {
  const scheme = selectedTerminalScheme(
    useExtensionsStore.getState(),
    readTerminalColorsChoice()
  )
  return scheme
    ? JSON.stringify([scheme.light ?? null, scheme.dark ?? null])
    : ""
}

const themeTokenListeners = new Set<() => void>()

/**
 * AppearanceProvider calls this right after it wrote a set of token
 * overrides that has (or just had) an extension theme in it: the panels'
 * background may have changed, which terminals following the interface
 * theme sample. Inline-style changes are not among the attributes terminals
 * observe, and the store change that removed a scheme can reach a terminal
 * before the provider removed the theme's tokens.
 */
export function notifyExtensionThemeApplied(): void {
  notify(themeTokenListeners)
}

/**
 * Hear the active terminal colors change: the choice (this window or
 * another), the chosen scheme's contribution, or an extension theme's
 * tokens applied or removed ({@link notifyExtensionThemeApplied}). Store
 * changes that leave the scheme as it was (a status-bar delta) are not
 * reported.
 */
export function subscribeTerminalColors(listener: () => void): () => void {
  let last = terminalColorsSignature()
  const check = () => {
    const next = terminalColorsSignature()
    if (next === last) return
    last = next
    listener()
  }
  const offStore = useExtensionsStore.subscribe(check)
  const offChoice = subscribeTerminalColorsChoice(check)
  themeTokenListeners.add(listener)
  return () => {
    offStore()
    offChoice()
    themeTokenListeners.delete(listener)
  }
}

// ---------------------------------------------------------------------------
// Quick messages (D50)
// ---------------------------------------------------------------------------

/** A quick message an extension contributes: read-only, inserted like a
 *  saved one. */
export interface ExtensionQuickMessage {
  /** `ext:<instance>:<id>` (a saved message's id is a number). */
  id: string
  /** In the current language. */
  title: string
  content: string
  /** The extension's title in the current language. */
  extensionTitle: string
}

/** One entry of the composer's quick-message list. */
export type ComposerQuickMessage = QuickMessage | ExtensionQuickMessage

export function isExtensionQuickMessage(
  message: ComposerQuickMessage
): message is ExtensionQuickMessage {
  return typeof message.id === "string"
}

/** The quick messages extensions offer now; none while the switch is off. */
export function offeredQuickMessages(
  state: OfferedView,
  locale: string
): ExtensionQuickMessage[] {
  if (!state.enabled) return []
  return selectQuickMessages(state.extensions).map(
    ({ key, extension, contribution }): ExtensionQuickMessage => ({
      id: key,
      title: resolveLocalizedText(contribution.title, locale),
      content: contribution.content,
      extensionTitle: resolveLocalizedText(extension.title, locale),
    })
  )
}

const NO_QUICK_MESSAGES: ExtensionQuickMessage[] = []

/**
 * {@link offeredQuickMessages} for the composer. The store's declarations
 * are selected (a stable reference across the live pushes: status-bar
 * counts, panel state), and the list is made only when they change.
 */
export function useOfferedQuickMessages(
  locale: string
): ExtensionQuickMessage[] {
  const extensions = useExtensionsStore((state) =>
    state.enabled ? state.extensions : null
  )
  return useMemo(
    () =>
      extensions
        ? offeredQuickMessages({ enabled: true, extensions }, locale)
        : NO_QUICK_MESSAGES,
    [extensions, locale]
  )
}
