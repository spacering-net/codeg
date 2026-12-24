// Recording from the microphone, as 16 kHz mono 16-bit samples.

export { MicError } from "./errors"
export { listMicrophones } from "./devices"
export { createVoiceCapture } from "./recorder"
export { micProblemNow } from "./support"

/** Why a recording lost its microphone for good. */
export type InterruptReason = "device_lost" | "muted" | "suspended"

/** Why a recording should end by itself. */
export type CaptureLimit = "max_length" | "silence"

export interface CapturedAudio {
  /** Everything recorded, the pieces of `onChunk` in one. */
  pcm: Int16Array
  /** The microphone was away in between, or did not come back. */
  interrupted: boolean
  /** There is nothing in it worth recognizing. */
  silent: boolean
}

export interface CaptureStartOptions {
  /** End a recording this long without a sound (`onLimit`). */
  silenceLimitMs?: number
}

export interface CaptureStarted {
  /** The microphone in use, as the browser names it. */
  label: string
  /** The one the person chose is not there; the default was taken. */
  fellBack: boolean
}

export type Unsubscribe = () => void

/** One recording. Make a new one for the next. */
export interface VoiceCapture {
  /**
   * Resolves when audio comes in; rejects with a {@link MicError}. The
   * microphone is the one `device-prefs` names. `cancel` or `stop` while it
   * is still starting closes it as soon as it opens.
   */
  start(options?: CaptureStartOptions): Promise<CaptureStarted>
  /** Ends it, taking a last quarter of a second for the end of the word. */
  stop(): Promise<CapturedAudio>
  /** Ends it and throws it away. */
  cancel(): void
  /** Everything recorded so far (again), for sending from `offset`. */
  pcm(): Int16Array
  /** The next piece, every 100 ms; `offset` is its first sample's place. */
  onChunk(cb: (pcm: Int16Array, offset: number) => void): Unsubscribe
  /** How loud it is, 0–1, every 100 ms. */
  onLevel(cb: (level: number) => void): Unsubscribe
  /** The microphone is gone and could not be brought back. Call `stop`. */
  onInterrupted(cb: (reason: InterruptReason) => void): Unsubscribe
  /** Long enough, or silent for too long. Call `stop`. */
  onLimit(cb: (limit: CaptureLimit) => void): Unsubscribe
}

export interface Microphone {
  deviceId: string
  label: string
}
