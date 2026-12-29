// One trial of voice input, step by step: ten seconds of recording, then
// what each step makes of it and how long it takes. It goes the way a
// dictation does, but keeps every step's result.

import {
  voiceAppend,
  voiceCancel,
  voiceFinish,
  voicePolish,
  voicePolishPrepare,
  voiceStart,
} from "@/lib/voice/api"
import {
  createVoiceCapture,
  MicError,
  type CapturedAudio,
} from "@/lib/voice/capture"
import { refreshVoice } from "@/lib/voice/store"
import { cleanTranscript } from "@/lib/voice/text"
import {
  MAX_CHUNK_SAMPLES,
  SAMPLE_RATE,
  type VoiceSettings,
  type VoiceTranscript,
} from "@/lib/voice/types"
import { randomUUID } from "@/lib/utils"

export const TRY_SECONDS = 10

export type TryStepName = "recognized" | "cleaned" | "polished"

export type TryStep =
  | { state: "running" }
  | { state: "done"; text: string; ms: number }
  | { state: "failed"; error: unknown }
  /** Polishing is turned off. */
  | { state: "off" }

export interface TryItState {
  phase: "starting" | "recording" | "working" | "done"
  /** Recorded so far. */
  seconds: number
  /** The recording, to play back. Good until the trial is disposed of. */
  audioUrl: string | null
  /** Why there is nothing to recognize: the microphone, or silence. */
  error: unknown
  /** `null`: not reached. */
  steps: Record<TryStepName, TryStep | null>
}

export interface TryIt {
  /** Ends the recording and goes on with it. */
  stop: () => void
  /** Ends whatever is under way and lets go of the recording. */
  dispose: () => void
}

export function startTryIt({
  settings: readSettings,
  uiLocale,
  onChange,
}: {
  /** Read when the recording has ended: a field may just be saving. */
  settings: () => VoiceSettings
  uiLocale: string
  onChange: (state: TryItState) => void
}): TryIt {
  const capture = createVoiceCapture()
  /** What was recorded to be recognized on this machine stays on it. */
  const onlyLocal = readSettings().engine === "local"
  /** The recognition and the polish the backend holds for this trial. */
  const held = new Set<string>()
  let over = false
  let ticker: ReturnType<typeof setInterval> | undefined
  let state: TryItState = {
    phase: "starting",
    seconds: 0,
    audioUrl: null,
    error: null,
    steps: { recognized: null, cleaned: null, polished: null },
  }

  const update = (patch: Partial<TryItState>) => {
    if (over) return
    state = { ...state, ...patch }
    onChange(state)
  }
  const setStep = (name: TryStepName, step: TryStep) =>
    update({ steps: { ...state.steps, [name]: step } })
  const fail = (error: unknown) => update({ phase: "done", error })

  const letGo = (id: string) => {
    held.delete(id)
    void voiceCancel(id).catch(() => {})
  }
  const hold = (id: string) => {
    if (over) {
      letGo(id)
      throw new Error("The trial is over")
    }
    held.add(id)
  }

  /** Runs one step and shows it; `null` when it failed. */
  const step = async <T>(
    name: TryStepName,
    work: () => Promise<T>,
    textOf: (value: T) => string
  ): Promise<T | null> => {
    setStep(name, { state: "running" })
    const from = performance.now()
    try {
      const value = await work()
      const ms = performance.now() - from
      setStep(name, { state: "done", text: textOf(value), ms })
      return value
    } catch (error) {
      setStep(name, { state: "failed", error })
      return null
    }
  }

  const recognize = async (pcm: Int16Array): Promise<VoiceTranscript> => {
    const { sessionId, live } = await voiceStart({ clientId: randomUUID() })
    hold(sessionId)
    try {
      // The page starts over once it hears of the switch (see `TryItSection`'s
      // key); this trial was quicker.
      if (onlyLocal && !live) {
        throw new Error("Recognition was switched to the cloud")
      }
      let offset = 0
      while (offset < pcm.length) {
        const { expectedOffset } = await voiceAppend(
          { sessionId, offset },
          pcm.subarray(offset, offset + MAX_CHUNK_SAMPLES)
        )
        if (expectedOffset <= offset) {
          throw new Error("The recording was not taken")
        }
        offset = expectedOffset
      }
      const transcript = await voiceFinish({
        sessionId,
        totalSamples: pcm.length,
      })
      held.delete(sessionId)
      return transcript
    } catch (error) {
      letGo(sessionId)
      throw error
    }
  }

  const work = async () => {
    update({ phase: "working" })
    let audio: CapturedAudio
    try {
      audio = await capture.stop()
    } catch (error) {
      fail(error)
      return
    }
    if (over) return
    if (audio.pcm.length > 0) {
      update({ audioUrl: URL.createObjectURL(wavBlob(audio.pcm)) })
    }
    if (audio.silent) {
      fail(new MicError("mic_silent"))
      return
    }

    const settings = readSettings()
    const { polish } = settings
    // As in a dictation, the agent starts while the words are recognized.
    const prepared =
      polish.enabled && polish.agent
        ? voicePolishPrepare(null).then(({ polishId }) => {
            hold(polishId)
            return polishId
          })
        : null
    // Told by the step that waits for it, if it comes to that.
    prepared?.catch(() => {})

    const heard = await step(
      "recognized",
      () => recognize(audio.pcm),
      ({ text }) => text.trim()
    )
    if (over) return
    const cleaning = {
      language: heard?.language ?? null,
      settingLanguage: settings.language,
      uiLocale,
      removeFillers: settings.removeFillers,
      terms: settings.terms,
      modelId: settings.engine === "local" ? settings.local.modelId : null,
    }
    const cleaned = heard?.text.trim()
      ? await step(
          "cleaned",
          () => cleanTranscript(heard.text, cleaning),
          (text) => text
        )
      : null
    if (over) return
    if (!cleaned) {
      void prepared?.then(letGo, () => {})
    } else if (!prepared) {
      setStep("polished", { state: "off" })
    } else {
      await step(
        "polished",
        async () => {
          const polishId = await prepared
          try {
            const { text } = await voicePolish({
              polishId,
              text: cleaned,
              before: "",
              after: "",
            })
            held.delete(polishId)
            return await cleanTranscript(text, { ...cleaning, polished: true })
          } catch (error) {
            letGo(polishId)
            throw error
          }
        },
        (text) => text
      )
    }
    update({ phase: "done" })
    // The model is loaded now, and on what it runs is known.
    void refreshVoice().catch(() => {})
  }

  const stop = () => {
    if (over || state.phase !== "recording") return
    clearInterval(ticker)
    void work()
  }

  capture.onInterrupted(stop)
  capture.onLimit(stop)
  onChange(state)
  capture.start().then(() => {
    if (over) return
    const from = Date.now()
    update({ phase: "recording" })
    ticker = setInterval(() => {
      const seconds = Math.floor((Date.now() - from) / 1000)
      if (seconds >= TRY_SECONDS) stop()
      else if (seconds !== state.seconds) update({ seconds })
    }, 200)
  }, fail)

  return {
    stop,
    dispose: () => {
      if (over) return
      over = true
      clearInterval(ticker)
      capture.cancel()
      for (const id of [...held]) letGo(id)
      if (state.audioUrl) URL.revokeObjectURL(state.audioUrl)
    },
  }
}

/** The samples as a WAV file, which every browser plays. */
export function wavBlob(pcm: Int16Array): Blob {
  const HEAD = 44
  const buffer = new ArrayBuffer(HEAD + pcm.length * 2)
  const view = new DataView(buffer)
  const ascii = (at: number, text: string) => {
    for (let i = 0; i < text.length; i++) {
      view.setUint8(at + i, text.charCodeAt(i))
    }
  }
  ascii(0, "RIFF")
  view.setUint32(4, HEAD - 8 + pcm.length * 2, true)
  ascii(8, "WAVE")
  ascii(12, "fmt ")
  view.setUint32(16, 16, true)
  view.setUint16(20, 1, true) // PCM
  view.setUint16(22, 1, true) // mono
  view.setUint32(24, SAMPLE_RATE, true)
  view.setUint32(28, SAMPLE_RATE * 2, true)
  view.setUint16(32, 2, true)
  view.setUint16(34, 16, true)
  ascii(36, "data")
  view.setUint32(40, pcm.length * 2, true)
  for (let i = 0; i < pcm.length; i++) {
    view.setInt16(HEAD + i * 2, pcm[i], true)
  }
  return new Blob([buffer], { type: "audio/wav" })
}
