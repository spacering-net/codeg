// The `voice_input` shortcut: one listener for the page, whichever of the
// mounted composers it is for. The hold/tap rules follow t3code's
// `useDictationShortcut.ts` (https://github.com/pingdotgg/t3code, MIT,
// Copyright (c) 2026 T3 Tools Inc.).

import { useEffect, useLayoutEffect, useRef, type RefObject } from "react"

import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { isImeCompositionKey } from "@/lib/ime-composition"
import {
  isShortcutRecorderArmed,
  matchShortcutEvent,
} from "@/lib/keyboard-shortcuts"

import { useVoiceDevicePrefs, type VoiceShortcutMode } from "./device-prefs"
import type { ComposerVoice } from "./use-composer-voice"

/** In `auto`, a press held this long was push-to-talk, a shorter one a tap. */
const HOLD_MS = 300

interface Latest {
  voice: ComposerVoice
  shortcut: string
  mode: VoiceShortcutMode
}

interface Entry {
  root: RefObject<HTMLElement | null>
  latest: RefObject<Latest>
}

interface Press {
  entry: Entry
  code: string
  modifiers: string[]
  startedAt: number
  mode: VoiceShortcutMode
}

const entries = new Set<Entry>()
let lastFocused: Entry | null = null
/** The press that started the recording, while its keys are down. */
let press: Press | null = null

/** Whether the app shows it: composers of other tabs, and of the page under
 *  a full-page view, stay mounted but `visibility: hidden` or `inert`. */
export function isOnScreen(el: Element): boolean {
  if (!el.isConnected || el.closest("[inert]")) return false
  if (typeof el.checkVisibility === "function") {
    return el.checkVisibility({ visibilityProperty: true })
  }
  // jsdom, and WebKit before 17.4.
  const style = getComputedStyle(el)
  return style.visibility !== "hidden" && style.display !== "none"
}

function holdsFocus(entry: Entry): boolean {
  return entry.root.current?.contains(document.activeElement) ?? false
}

function pickEntry(): Entry | null {
  const all = [...entries]
  const dictating = all.find((entry) => {
    const { phase } = entry.latest.current.voice
    return phase === "starting" || phase === "recording"
  })
  if (dictating) return dictating
  const shown = all.filter((entry) => {
    const root = entry.root.current
    return (
      root !== null &&
      entry.latest.current.voice.visible &&
      isOnScreen(root) &&
      // Behind an open dialog or menu.
      !root.closest('[aria-hidden="true"]')
    )
  })
  const focused = shown.find(holdsFocus)
  if (focused) return focused
  if (lastFocused && shown.includes(lastFocused)) return lastFocused
  return shown.length === 1 ? shown[0] : null
}

function onKeyDown(event: KeyboardEvent): void {
  if (event.defaultPrevented || isShortcutRecorderArmed()) return
  if (isImeCompositionKey(event)) return
  // The same shortcut in every entry: it is the window's setting.
  const [first] = entries
  if (!first || !matchShortcutEvent(event, first.latest.current.shortcut))
    return
  // A Ctrl chord belongs to a focused terminal, as for the tab keys.
  if (
    event.ctrlKey &&
    !event.metaKey &&
    event.target instanceof Element &&
    event.target.closest('[data-terminal-panel-region="true"]')
  ) {
    return
  }
  const entry = pickEntry()
  if (!entry) return
  event.preventDefault()
  // Still held after the recording ended by itself: not a new one.
  if (event.repeat) return
  // The last press may never have been seen to end; this one counts anyway.
  press = null

  const { voice, mode } = entry.latest.current
  if (voice.phase === "starting" || voice.phase === "recording") {
    voice.finish()
    return
  }
  if (voice.disabled) return
  if (voice.phase === "error" && voice.canRetry) {
    // Starting anew would lose what was said.
    voice.retry()
    return
  }
  if (voice.phase !== "idle" && voice.phase !== "error") return
  voice.start()
  if (mode === "toggle") return
  press = {
    entry,
    code: event.code || event.key,
    modifiers: [
      event.metaKey && "Meta",
      event.ctrlKey && "Control",
      event.altKey && "Alt",
      event.shiftKey && "Shift",
    ].filter((key): key is string => typeof key === "string"),
    startedAt: performance.now(),
    mode,
  }
}

function release(): void {
  const ended = press
  if (!ended) return
  press = null
  const heldFor = performance.now() - ended.startedAt
  if (ended.mode === "auto" && heldFor < HOLD_MS) return
  const { voice } = ended.entry.latest.current
  // `idle` too: a press shorter than a render has not shown as started yet.
  if (
    !voice.setupOpen &&
    (voice.phase === "idle" ||
      voice.phase === "starting" ||
      voice.phase === "recording")
  ) {
    voice.finish()
  }
}

function onKeyUp(event: KeyboardEvent): void {
  if (!press) return
  // macOS says nothing of a letter let go while ⌘ is down, so a modifier
  // let go ends the press as well.
  if (
    (event.code || event.key) === press.code ||
    press.modifiers.includes(event.key)
  ) {
    release()
  }
}

function onFocusIn(event: FocusEvent): void {
  if (!(event.target instanceof Node)) return
  for (const entry of entries) {
    if (entry.root.current?.contains(event.target)) lastFocused = entry
  }
}

function register(entry: Entry): () => void {
  if (entries.size === 0) {
    document.addEventListener("keydown", onKeyDown)
    document.addEventListener("focusin", onFocusIn)
    window.addEventListener("keyup", onKeyUp, true)
    window.addEventListener("blur", release)
  }
  entries.add(entry)
  if (holdsFocus(entry)) lastFocused = entry
  return () => {
    entries.delete(entry)
    if (lastFocused === entry) lastFocused = null
    // The composer went away, and ended its recording itself.
    if (press?.entry === entry) press = null
    if (entries.size > 0) return
    document.removeEventListener("keydown", onKeyDown)
    document.removeEventListener("focusin", onFocusIn)
    window.removeEventListener("keyup", onKeyUp, true)
    window.removeEventListener("blur", release)
  }
}

/**
 * The `voice_input` shortcut for one composer. Many may be mounted: a press
 * goes to the one that is dictating, else to the one with the focus, else to
 * the last one that had it and is still on screen, else to the only one on
 * screen.
 */
export function useVoiceShortcut(
  voice: ComposerVoice,
  /** The composer's outermost element. */
  rootRef: RefObject<HTMLElement | null>
): void {
  const { shortcuts } = useShortcutSettings()
  const { shortcutMode } = useVoiceDevicePrefs()
  const now: Latest = {
    voice,
    shortcut: shortcuts.voice_input,
    mode: shortcutMode,
  }
  const latest = useRef(now)
  useLayoutEffect(() => {
    latest.current = now
  })
  useEffect(() => register({ root: rootRef, latest }), [rootRef])
}
