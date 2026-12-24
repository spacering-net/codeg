"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { toErrorMessage } from "@/lib/app-error"
import { voiceErrorCode } from "@/lib/voice/api"
import { MicError } from "@/lib/voice/capture"
import { saveVoiceSettings, useVoiceStore } from "@/lib/voice/store"
import type { VoiceProblem, VoiceSettings } from "@/lib/voice/types"

export type VoiceSettingsChange = (settings: VoiceSettings) => VoiceSettings

let queue: Promise<unknown> = Promise.resolve()

/**
 * Changes the settings. They are stored whole, so the changes go one after
 * the other, each made to what the one before it left: a text field saving
 * as it loses the focus to a switch must not undo the switch.
 */
export function updateVoiceSettings(
  change: VoiceSettingsChange
): Promise<VoiceSettings> {
  const run = queue.then(() => {
    const { settings } = useVoiceStore.getState()
    if (!settings) throw new Error("The voice settings were not read yet")
    return saveVoiceSettings(change(settings))
  })
  queue = run.catch(() => {})
  return run
}

/** Saves a change; a failure is told, and answered with `false`. */
export type SaveVoiceChange = (change: VoiceSettingsChange) => Promise<boolean>

export function useSaveVoiceChange(): SaveVoiceChange {
  const t = useTranslations("VoiceSettings")
  return useCallback(
    async (change) => {
      try {
        await updateVoiceSettings(change)
        return true
      } catch (error) {
        toast.error(t("saveFailed"), { description: toErrorMessage(error) })
        return false
      }
    },
    [t]
  )
}

const TEXT_SAVE_DELAY_MS = 800

export interface TextDraft {
  value: string
  onChange: (text: string) => void
  onBlur: () => void
}

/**
 * A text field that saves by itself: shortly after the last key, when it
 * loses the focus, and when it goes away. It shows what is being typed, not
 * what was stored of it, until it is left.
 */
export function useTextDraft({
  saved,
  save,
  keepDraft,
}: {
  saved: string
  save: (text: string) => Promise<boolean>
  /** Keep showing this text after it was left, e.g. as part of it could not
   *  be stored and the user should see which. */
  keepDraft?: (text: string) => boolean
}): TextDraft {
  const [draft, setDraft] = useState<string | null>(null)
  const pending = useRef<string | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const last = useRef<Promise<boolean>>(Promise.resolve(true))
  const saveRef = useRef(save)
  useEffect(() => {
    saveRef.current = save
  })

  const flush = useCallback((): Promise<boolean> => {
    clearTimeout(timer.current)
    const text = pending.current
    if (text !== null) {
      pending.current = null
      const saving = saveRef.current(text).then((ok) => {
        // Not stored: the next flush tries again, unless a newer text is
        // being saved already.
        if (!ok && last.current === saving) pending.current ??= text
        return ok
      })
      last.current = saving
    }
    return last.current
  }, [])
  useEffect(() => () => void flush(), [flush])

  return {
    value: draft ?? saved,
    onChange: (text) => {
      setDraft(text)
      pending.current = text
      clearTimeout(timer.current)
      timer.current = setTimeout(() => void flush(), TEXT_SAVE_DELAY_MS)
    },
    onBlur: () => {
      if (draft === null) return
      const saving = flush()
      void saving.then((ok) => {
        if (!ok || last.current !== saving || pending.current !== null) return
        if (!keepDraft?.(draft)) setDraft(null)
      })
    },
  }
}

/** The wording of what went wrong with voice input. */
export function useVoiceProblemText(): {
  problemText: (problem: VoiceProblem) => string
  /** The same for a failed call or a microphone that did not start. */
  errorText: (error: unknown) => string
} {
  const t = useTranslations("Voice.errors")
  const problemText = useCallback(
    (problem: VoiceProblem): string =>
      problem === "engine_missing" && process.env.NODE_ENV === "development"
        ? t("engine_missing_dev")
        : t(problem),
    [t]
  )
  const errorText = useCallback(
    (error: unknown): string => {
      const problem =
        error instanceof MicError ? error.problem : voiceErrorCode(error)
      return problem ? problemText(problem) : toErrorMessage(error)
    },
    [problemText]
  )
  return { problemText, errorText }
}
