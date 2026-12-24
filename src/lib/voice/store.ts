// The voice settings and status, once per page, for every microphone button
// and the settings page. Read on first use and again when the backend says
// they changed.

import { useEffect } from "react"
import { create } from "zustand"

import { getShellTransport } from "@/lib/transport"

import {
  onVoiceModel,
  onVoiceSettings,
  voiceGetSettings,
  voiceGetStatus,
  voiceSetSettings,
} from "./api"
import type { VoiceSettings, VoiceStatus } from "./types"

interface VoiceStore {
  /** `null` until read. */
  settings: VoiceSettings | null
  status: VoiceStatus | null
}

export const useVoiceStore = create<VoiceStore>(() => ({
  settings: null,
  status: null,
}))

let latest = 0

/** Reads both again. A failure keeps what was there. */
export async function refreshVoice(): Promise<void> {
  const mine = ++latest
  const [settings, status] = await Promise.all([
    voiceGetSettings(),
    voiceGetStatus(),
  ])
  if (mine === latest) useVoiceStore.setState({ settings, status })
}

/** Stores the settings; the store holds them as the backend kept them. */
export async function saveVoiceSettings(
  settings: VoiceSettings
): Promise<VoiceSettings> {
  const kept = await voiceSetSettings(settings)
  useVoiceStore.setState({ settings: kept })
  await refreshVoice().catch(() => {})
  return kept
}

let started = false

function start(): void {
  if (started) return
  started = true
  const refresh = () => {
    void refreshVoice().catch((err: unknown) => {
      console.warn("[voice] could not read the settings:", err)
    })
  }
  void onVoiceSettings(refresh).catch(() => {})
  void onVoiceModel((model) => {
    const { status } = useVoiceStore.getState()
    const before = status?.models.find((m) => m.id === model.id)
    if (status) {
      const models = status.models.map((m) => (m.id === model.id ? model : m))
      useVoiceStore.setState({ status: { ...status, models } })
    }
    // Ready, failed, gone: whether a recording would work may have changed.
    if (before?.state !== model.state) refresh()
  }).catch(() => {})
  getShellTransport().onReady?.(refresh)
  refresh()
}

/** The settings and status, read when the first caller mounts. */
export function useVoiceState(): VoiceStore {
  useEffect(start, [])
  return useVoiceStore()
}

/** The settings alone: a download's progress does not render its callers. */
export function useVoiceSettings(): VoiceSettings | null {
  useEffect(start, [])
  return useVoiceStore((state) => state.settings)
}

/** Forgets everything: for tests. */
export function resetVoiceStoreForTests(): void {
  started = false
  latest = 0
  useVoiceStore.setState({ settings: null, status: null })
}
