// One open microphone wired to the audio thread.

import { SAMPLE_RATE } from "../types"
import { stopStream } from "./devices"
import { MicError, endedEarly } from "./errors"
import { rmsOf } from "./level"
import { Resampler, toPcm16 } from "./resampler"

const WORKLET_URL = "/voice/capture-worklet.js"
/** A Bluetooth headset takes a second or two to switch to its microphone. */
const START_TIMEOUT_MS = 5000
const DRAIN_TIMEOUT_MS = 300

export interface AudioBlock {
  pcm: Int16Array
  /** Of the samples as the device gave them. */
  rms: number
}

export interface MicGraph {
  readonly track: MediaStreamTrack
  readonly context: AudioContext
  /** Audio of the person speaking is coming in, as far as the browser says. */
  healthy(): boolean
  /** Where the audio goes; what came before goes there first. */
  listen(sink: (block: AudioBlock) => void): void
  /** Brings in what has not filled a block yet. */
  drain(): Promise<void>
  close(): void
}

/** `promise`, unless `signal` or the time comes first. */
function within<T>(
  promise: Promise<T>,
  ms: number,
  signal: AbortSignal
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(endedEarly())
    const timer = setTimeout(
      () => reject(new MicError("mic_busy", "The microphone did not start")),
      ms
    )
    signal.addEventListener("abort", onAbort, { once: true })
    if (signal.aborted) onAbort()
    promise.then(resolve, reject).finally(() => {
      clearTimeout(timer)
      signal.removeEventListener("abort", onAbort)
    })
  })
}

async function loadWorklet(context: AudioContext): Promise<void> {
  try {
    await context.audioWorklet.addModule(WORKLET_URL)
    return
  } catch {
    // A webview may keep worklets from the app's own scheme or from a
    // service worker that has the file; the page itself can read it.
  }
  try {
    const response = await fetch(WORKLET_URL)
    if (!response.ok) throw new Error(`HTTP ${response.status}`)
    const url = URL.createObjectURL(
      new Blob([await response.text()], { type: "text/javascript" })
    )
    try {
      await context.audioWorklet.addModule(url)
    } finally {
      URL.revokeObjectURL(url)
    }
  } catch (error) {
    throw new MicError(
      "mic_unsupported",
      `The recorder did not load: ${String(error)}`
    )
  }
}

/**
 * Wires `stream` up and resolves with the first audio out of it. The stream
 * is the graph's from here on: it is closed with it, when this fails, and at
 * once when `signal` comes first.
 */
export async function openGraph(
  stream: MediaStream,
  signal: AbortSignal
): Promise<MicGraph> {
  let context: AudioContext | null = null
  let source: MediaStreamAudioSourceNode | null = null
  let node: AudioWorkletNode | null = null
  let closed = false
  const close = () => {
    if (closed) return
    closed = true
    source?.disconnect()
    node?.disconnect()
    stopStream(stream)
    if (context && context.state !== "closed") {
      void context.close().catch(() => {})
    }
  }

  signal.addEventListener("abort", close, { once: true })
  try {
    if (signal.aborted) throw endedEarly()
    const track = stream.getAudioTracks()[0]
    if (!track) throw new MicError("mic_missing")

    // At the device's own rate: asking for 16 kHz can record silence on
    // macOS. Made once the microphone is open, since that changes the rate
    // of a Bluetooth headset, and since Safari lets a page that records
    // start audio without a click.
    const audio = new AudioContext()
    context = audio
    await within(
      Promise.all([audio.resume(), loadWorklet(audio)]),
      START_TIMEOUT_MS,
      signal
    )

    const resampler = new Resampler(audio.sampleRate, SAMPLE_RATE)
    const waiting: AudioBlock[] = []
    let sink = (block: AudioBlock) => {
      waiting.push(block)
    }
    const emit = (samples: Float32Array, rms: number) => {
      if (samples.length > 0) sink({ pcm: toPcm16(samples), rms })
    }
    let onFirst = () => {}
    let onDrained = () => {}

    const worklet = new AudioWorkletNode(audio, "codeg-voice-capture", {
      channelCount: 1,
      channelCountMode: "explicit",
    })
    node = worklet
    worklet.port.onmessage = ({
      data,
    }: MessageEvent<Float32Array | "flushed">) => {
      if (closed) return
      if (data === "flushed") {
        onDrained()
        return
      }
      emit(resampler.process(data), rmsOf(data))
      onFirst()
    }
    source = audio.createMediaStreamSource(stream)
    source.connect(worklet)
    // It puts out silence; without a destination nothing would run it.
    worklet.connect(audio.destination)
    await within(
      new Promise<void>((resolve) => {
        onFirst = resolve
      }),
      START_TIMEOUT_MS,
      signal
    )
    signal.removeEventListener("abort", close)

    return {
      track,
      context: audio,
      healthy: () =>
        !closed &&
        track.readyState === "live" &&
        !track.muted &&
        audio.state === "running",
      listen(next) {
        sink = next
        for (const block of waiting.splice(0)) next(block)
      },
      async drain() {
        await new Promise<void>((resolve) => {
          const timer = setTimeout(resolve, DRAIN_TIMEOUT_MS)
          onDrained = () => {
            clearTimeout(timer)
            resolve()
          }
          worklet.port.postMessage("flush")
        })
        emit(resampler.flush(), 0)
      },
      close,
    }
  } catch (error) {
    signal.removeEventListener("abort", close)
    close()
    throw error
  }
}
