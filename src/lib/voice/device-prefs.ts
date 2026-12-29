// What voice input remembers for this device alone (this browser or this
// desktop app), not with the settings the backend keeps.

import { useSyncExternalStore } from "react"

const STORAGE_KEY = "settings:voice-device:v1"
const CHANGED_EVENT = "codeg:voice-device-prefs"

/** `auto`: holding the shortcut longer than a tap is push-to-talk, a tap
 *  starts and the next one ends. */
export type VoiceShortcutMode = "auto" | "hold" | "toggle"

export interface VoiceDevicePrefs {
  /** The microphone; `null`: the system's default. Both its id and name are
   *  kept, since the id changes. */
  mic: { deviceId: string; label: string } | null
  shortcutMode: VoiceShortcutMode
}

const DEFAULTS: VoiceDevicePrefs = { mic: null, shortcutMode: "auto" }

function parse(raw: string | null): VoiceDevicePrefs {
  if (!raw) return DEFAULTS
  try {
    const value = JSON.parse(raw) as Partial<VoiceDevicePrefs> | null
    const mic = value?.mic
    const mode = value?.shortcutMode
    return {
      mic:
        typeof mic?.deviceId === "string" && typeof mic.label === "string"
          ? { deviceId: mic.deviceId, label: mic.label }
          : null,
      shortcutMode:
        mode === "hold" || mode === "toggle" ? mode : DEFAULTS.shortcutMode,
    }
  } catch {
    return DEFAULTS
  }
}

let cachedRaw: string | null = null
let cached = DEFAULTS

export function readVoiceDevicePrefs(): VoiceDevicePrefs {
  let raw: string | null = null
  try {
    raw = window.localStorage.getItem(STORAGE_KEY)
  } catch {
    // No storage: the defaults.
  }
  if (raw !== cachedRaw) {
    cachedRaw = raw
    cached = parse(raw)
  }
  return cached
}

export function writeVoiceDevicePrefs(patch: Partial<VoiceDevicePrefs>): void {
  const next = { ...readVoiceDevicePrefs(), ...patch }
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
  } catch {
    // Not kept, then.
  }
  window.dispatchEvent(new Event(CHANGED_EVENT))
}

function subscribe(listener: () => void): () => void {
  window.addEventListener(CHANGED_EVENT, listener)
  window.addEventListener("storage", listener)
  return () => {
    window.removeEventListener(CHANGED_EVENT, listener)
    window.removeEventListener("storage", listener)
  }
}

export function useVoiceDevicePrefs(): VoiceDevicePrefs {
  return useSyncExternalStore(subscribe, readVoiceDevicePrefs, () => DEFAULTS)
}
