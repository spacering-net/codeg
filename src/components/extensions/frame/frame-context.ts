"use client"

/**
 * What an iframe panel is told about where it is shown
 * (`codeg_extension::frame::FrameContext`): Codeg's theme (its CSS
 * variables, light or dark, the zoom, and the interface font's file when
 * Codeg bundles it), the interface language, the
 * window's workspace and conversation, and the panel's last launch. Sent in
 * `frame/ready` and, on every change, as `frame/context`.
 */

import { useContext, useEffect, useMemo, useState } from "react"

import { AppearanceContext } from "@/components/appearance-provider"
import { useFrameFont } from "@/components/extensions/frame/frame-font"
import { CUSTOM_THEME_TOKENS } from "@/lib/custom-style"
import type {
  FrameContext,
  FrameConversation,
  FrameLaunch,
  FrameTheme,
  FrameWorkspace,
} from "@/lib/extensions/types.gen"

// No zoom: an iframe that is not told keeps 16px, Codeg's 100%.
const EMPTY_THEME: FrameTheme = { mode: "light", variables: {} }

/** The interface font (`AppearanceProvider` sets it on `<html>`). */
const FONT_SANS = "--font-sans"

/** The panels' opacity over a workspace background. */
const SURFACE_ALPHA = "--ws-surface-alpha"

/**
 * Codeg's theme as `root` (the `<html>` element) has it now: the theme
 * tokens (`CUSTOM_THEME_TOKENS`, as `--<token>`) with their computed values,
 * the interface font (`--font-sans`, inline first), the panels' opacity
 * (`--ws-surface-alpha`) only while a workspace background is on
 * (`data-workspace-bg="on"`: the variable has a value either way), and the
 * `dark` class. The zoom and the font's file are not read here (see
 * {@link useFrameTheme}).
 */
export function readFrameTheme(root: HTMLElement): FrameTheme {
  const computed = getComputedStyle(root)
  const variables: Record<string, string> = {}
  for (const token of CUSTOM_THEME_TOKENS) {
    const name = `--${token}`
    // Inline overrides first, in case the computed style does not resolve
    // custom properties (jsdom).
    const value =
      computed.getPropertyValue(name).trim() ||
      root.style.getPropertyValue(name).trim()
    if (value) variables[name] = value
  }
  const font =
    root.style.getPropertyValue(FONT_SANS).trim() ||
    computed.getPropertyValue(FONT_SANS).trim()
  if (font) variables[FONT_SANS] = font
  if (root.getAttribute("data-workspace-bg") === "on") {
    const alpha =
      root.style.getPropertyValue(SURFACE_ALPHA).trim() ||
      computed.getPropertyValue(SURFACE_ALPHA).trim()
    if (alpha) variables[SURFACE_ALPHA] = alpha
  }
  return {
    mode: root.classList.contains("dark") ? "dark" : "light",
    variables,
  }
}

/** Whether two themes are the same. */
export function sameFrameTheme(a: FrameTheme, b: FrameTheme): boolean {
  if (a.mode !== b.mode) return false
  if ((a.zoom ?? null) !== (b.zoom ?? null)) return false
  if ((a.font?.family ?? null) !== (b.font?.family ?? null)) return false
  if ((a.font?.data ?? null) !== (b.font?.data ?? null)) return false
  const aKeys = Object.keys(a.variables)
  if (aKeys.length !== Object.keys(b.variables).length) return false
  return aKeys.every((key) => a.variables[key] === b.variables[key])
}

/**
 * How long `<html>` must stay unchanged before a theme change is taken.
 * Switching light and dark changes it in steps a few milliseconds apart
 * (the `dark` class, then the theme's inline tokens for the new mode), and
 * each step alone is a half-switched theme; taking only the settled one
 * pushes one `frame/context` per switch.
 */
export const FRAME_THEME_SETTLE_MS = 50

/**
 * Codeg's current theme, kept current: follows `<html>`'s `class`, `style`,
 * `data-theme` and `data-workspace-bg` (dark mode, token overrides and the
 * font, the theme color, the workspace background), the way
 * `AppearanceProvider` follows dark mode, once they have settled
 * (`FRAME_THEME_SETTLE_MS`), with `AppearanceProvider`'s zoom (none outside
 * it) and, once it is read, the interface font's file (`useFrameFont`). The
 * value only changes when the theme does.
 */
export function useFrameTheme(): FrameTheme {
  const zoom = useContext(AppearanceContext)?.zoomLevel ?? null
  const theme = useDocumentTheme()
  const font = useFrameFont(theme.variables[FONT_SANS])
  return useMemo(() => {
    if (zoom === null && font === null) return theme
    const next: FrameTheme = { ...theme }
    if (zoom !== null) next.zoom = zoom
    if (font !== null) next.font = font
    return next
  }, [theme, zoom, font])
}

/** {@link useFrameTheme} without the zoom and font file: what `<html>` says. */
function useDocumentTheme(): FrameTheme {
  const [theme, setTheme] = useState<FrameTheme>(() =>
    typeof document === "undefined"
      ? EMPTY_THEME
      : readFrameTheme(document.documentElement)
  )
  useEffect(() => {
    const root = document.documentElement
    let timer: ReturnType<typeof setTimeout> | undefined
    const sync = () => {
      timer = undefined
      const next = readFrameTheme(root)
      setTheme((previous) => (sameFrameTheme(previous, next) ? previous : next))
    }
    const settle = () => {
      if (timer !== undefined) clearTimeout(timer)
      timer = setTimeout(sync, FRAME_THEME_SETTLE_MS)
    }
    sync()
    const observer = new MutationObserver(settle)
    observer.observe(root, {
      attributes: true,
      attributeFilter: ["class", "style", "data-theme", "data-workspace-bg"],
    })
    return () => {
      observer.disconnect()
      if (timer !== undefined) clearTimeout(timer)
    }
  }, [])
  return theme
}

/** The context for `frame/ready` and `frame/context`. */
export function buildFrameContext(args: {
  theme: FrameTheme
  locale: string
  workspace: FrameWorkspace | null
  conversation: FrameConversation | null
}): FrameContext {
  const context: FrameContext = { theme: args.theme, locale: args.locale }
  if (args.workspace) context.workspace = args.workspace
  if (args.conversation) context.conversation = args.conversation
  return context
}

/** `context` with the frame's launch, if it has one. */
export function withFrameLaunch(
  context: FrameContext,
  launch: FrameLaunch | null
): FrameContext {
  return launch ? { ...context, launch } : context
}
