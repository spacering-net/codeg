import { MAX_RECORDING_SECONDS, SAMPLE_RATE } from "../types"
import { MicError, endedEarly, toMicError } from "./errors"
import type { AudioBlock } from "./graph"
import type {
  CaptureLimit,
  CaptureStartOptions,
  CaptureStarted,
  CapturedAudio,
  InterruptReason,
  Unsubscribe,
  VoiceCapture,
} from "./index"
import { holdAwake } from "./keep-awake"
import { SoundMeter, loudness } from "./level"
import { openMicrophone, type LiveMicrophone } from "./microphone"

/** Never one more than this: the backend refuses a longer recording. */
const MAX_SAMPLES = MAX_RECORDING_SECONDS * SAMPLE_RATE
/** Said a little earlier, so that the last word still fits. */
const LIMIT_SAMPLES = MAX_SAMPLES - SAMPLE_RATE / 2

/** All samples so far, in one piece that grows. */
class Recording {
  private samples = new Int16Array(30 * SAMPLE_RATE)
  length = 0

  /** Returns the part that still fit. */
  add(pcm: Int16Array): Int16Array {
    const fitting =
      this.length + pcm.length > MAX_SAMPLES
        ? pcm.slice(0, MAX_SAMPLES - this.length)
        : pcm
    const needed = this.length + fitting.length
    if (needed > this.samples.length) {
      const grown = new Int16Array(
        Math.min(MAX_SAMPLES, Math.max(needed, this.samples.length * 2))
      )
      grown.set(this.all())
      this.samples = grown
    }
    this.samples.set(fitting, this.length)
    this.length = needed
    return fitting
  }

  /** A view: samples once recorded do not change under it. */
  all(): Int16Array {
    return this.samples.subarray(0, this.length)
  }

  /** Gives back the room kept for more. */
  close(): void {
    this.samples = this.samples.slice(0, this.length)
  }

  clear(): void {
    this.samples = new Int16Array(0)
    this.length = 0
  }
}

function listeners<Args extends unknown[]>() {
  const callbacks = new Set<(...args: Args) => void>()
  return {
    add(callback: (...args: Args) => void): Unsubscribe {
      callbacks.add(callback)
      return () => {
        callbacks.delete(callback)
      }
    },
    call(...args: Args): void {
      for (const callback of [...callbacks]) callback(...args)
    },
  }
}

export function createVoiceCapture(): VoiceCapture {
  let phase: "new" | "starting" | "recording" | "stopping" | "ended" = "new"
  /** Its signal closes everything that is open or still opening. */
  const life = new AbortController()
  const recording = new Recording()
  const meter = new SoundMeter()
  const chunks = listeners<[Int16Array, number]>()
  const levels = listeners<[number]>()
  const interruptions = listeners<[InterruptReason]>()
  const limits = listeners<[CaptureLimit]>()
  let microphone: LiveMicrophone | null = null
  let interrupted = false
  let silenceLimit = Infinity
  /** Where the last voice was, in samples. */
  let heardAt = 0
  let limitReached = false
  let stopped: Promise<CapturedAudio> | null = null
  let letSleep = () => {}

  const end = () => {
    phase = "ended"
    life.abort()
    letSleep()
  }

  const reach = (limit: CaptureLimit) => {
    if (limitReached || phase !== "recording") return
    limitReached = true
    limits.call(limit)
  }

  const onBlock = ({ pcm, rms }: AudioBlock) => {
    const offset = recording.length
    const added = recording.add(pcm)
    if (meter.add(rms)) heardAt = recording.length
    if (added.length > 0) chunks.call(added, offset)
    levels.call(loudness(rms))
    if (recording.length >= LIMIT_SAMPLES) reach("max_length")
    else if (recording.length - heardAt >= silenceLimit) reach("silence")
  }

  const start = async (
    options: CaptureStartOptions = {}
  ): Promise<CaptureStarted> => {
    if (phase !== "new") {
      throw phase === "ended"
        ? endedEarly()
        : new MicError("mic_busy", "This recording has already begun")
    }
    phase = "starting"
    if (options.silenceLimitMs !== undefined) {
      silenceLimit = (options.silenceLimitMs / 1000) * SAMPLE_RATE
    }
    // A permission prompt can stay open for as long as the person likes;
    // whoever ends the recording does not wait for it.
    const ended = new Promise<never>((_, reject) => {
      life.signal.addEventListener("abort", () => reject(endedEarly()))
    })
    try {
      microphone = await Promise.race([
        openMicrophone(
          {
            onBlock,
            onInterrupted: () => {
              interrupted = true
            },
            onLost: (reason) => interruptions.call(reason),
          },
          life.signal
        ),
        ended,
      ])
      if (life.signal.aborted) throw endedEarly()
    } catch (error) {
      end()
      throw toMicError(error)
    }
    phase = "recording"
    letSleep = holdAwake()
    return { label: microphone.label, fellBack: microphone.fellBack }
  }

  const finish = async (): Promise<CapturedAudio> => {
    if (phase === "recording") {
      phase = "stopping"
      await microphone?.finish()
    }
    // Cancelled meanwhile: that ended it, and there is nothing left.
    if (!life.signal.aborted) end()
    recording.close()
    return {
      pcm: recording.all(),
      interrupted,
      silent: recording.length === 0 || meter.silent,
    }
  }

  return {
    start,
    stop: () => (stopped ??= finish()),
    cancel() {
      if (phase === "ended") return
      end()
      recording.clear()
    },
    pcm: () => recording.all(),
    onChunk: chunks.add,
    onLevel: levels.add,
    onInterrupted: interruptions.add,
    onLimit: limits.add,
  }
}
