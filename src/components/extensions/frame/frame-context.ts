"use client"

/**
 * What an iframe panel is told about where it is shown
 * (`codeg_extension::frame::FrameContext`): Codeg's theme (its CSS
 * variables and light or dark), the interface language, and the window's
 * workspace and conversation. Sent in `frame/ready` and, on every change,
 * as `frame/context`.
 */

import { useEffect, useState } from "react"

import { CUSTOM_THEME_TOKENS } from "@/lib/custom-style"
import type {
  FrameContext,
  FrameConversation,
  FrameTheme,
  FrameWorkspace,
} from "@/lib/extensions/types.gen"

const EMPTY_THEME: FrameTheme = { mode: "light", variables: {} }

/**
 * Codeg's theme as `root` (the `<html>` element) has it now: the theme
 * tokens (`CUSTOM_THEME_TOKENS`, as `--<token>`) with their computed values,
 * and the `dark` class.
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
  return {
    mode: root.classList.contains("dark") ? "dark" : "light",
    variables,
  }
}

/** Whether two themes are the same. */
export function sameFrameTheme(a: FrameTheme, b: FrameTheme): boolean {
  if (a.mode !== b.mode) return false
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
 * Codeg's current theme, kept current: follows `<html>`'s `class`, `style`
 * and `data-theme` (dark mode, token overrides, the theme color), the way
 * `AppearanceProvider` follows dark mode, once they have settled
 * (`FRAME_THEME_SETTLE_MS`). The value only changes when the theme does.
 */
export function useFrameTheme(): FrameTheme {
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
      attributeFilter: ["class", "style", "data-theme"],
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
