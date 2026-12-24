// A browser's microphones and audio thread for the tests. The recorder's
// worklet script is the real one.

import { readFileSync } from "node:fs"
import path from "node:path"
import { vi } from "vitest"

import type { Microphone } from "./index"

interface Processor {
  process(inputs: Float32Array[][]): boolean
}
type Port = {
  onmessage: ((event: { data: unknown }) => void) | null
  postMessage(data: unknown): void
}

function loadProcessor(rate: number, port: Port): Processor {
  let registered: (new () => Processor) | undefined
  class AudioWorkletProcessor {
    port = port
  }
  const script = readFileSync(
    path.resolve(process.cwd(), "public/voice/capture-worklet.js"),
    "utf8"
  )
  new Function(
    "AudioWorkletProcessor",
    "registerProcessor",
    "sampleRate",
    script
  )(
    AudioWorkletProcessor,
    (_name: string, processor: new () => Processor) => {
      registered = processor
    },
    rate
  )
  if (!registered) throw new Error("the worklet registered nothing")
  return new registered()
}

export class FakeTrack extends EventTarget {
  readyState = "live"
  muted = false
  constructor(
    readonly deviceId: string,
    readonly label: string
  ) {
    super()
  }
  stop() {
    this.readyState = "ended"
  }
  /** The device goes away. */
  unplug() {
    this.readyState = "ended"
    this.dispatchEvent(new Event("ended"))
  }
  setMuted(muted: boolean) {
    this.muted = muted
    this.dispatchEvent(new Event(muted ? "mute" : "unmute"))
  }
}

export function fakeStream(track: FakeTrack): MediaStream {
  return {
    getTracks: () => [track],
    getAudioTracks: () => [track],
  } as unknown as MediaStream
}

export interface FakeContext extends EventTarget {
  state: string
  node: { processor: Processor } | null
  track: FakeTrack | null
  /** The system takes the audio away. */
  suspend(): void
}

/** Puts it all on `navigator` and the window. `vi.unstubAllGlobals` takes
 *  the window's half back; the other is replaced by the next one. */
export function fakeBrowser(devices: Microphone[]) {
  const browser = {
    rate: 48_000,
    devices,
    /** Labels are kept back until a microphone was opened. */
    named: true,
    /** Whether a suspended context can be resumed. */
    canResume: true,
    tracks: [] as FakeTrack[],
    contexts: [] as FakeContext[],
    addModule: vi.fn<(url: string) => Promise<void>>(async () => {}),
    getUserMedia: vi.fn(
      async (constraints: MediaStreamConstraints): Promise<MediaStream> => {
        const audio = constraints.audio as { deviceId?: { exact: string } }
        const id = audio.deviceId?.exact
        const device = id
          ? browser.devices.find(({ deviceId }) => deviceId === id)
          : browser.devices[0]
        if (!device) {
          throw new DOMException(
            "gone",
            id ? "OverconstrainedError" : "NotFoundError"
          )
        }
        browser.named = true
        const track = new FakeTrack(device.deviceId, device.label)
        browser.tracks.push(track)
        return fakeStream(track)
      }
    ),
    /** Lets every open microphone hear this much of a tone. */
    say(ms: number, amplitude = 0.2, stepMs = 10): void {
      const samples = new Float32Array((browser.rate * stepMs) / 1000)
      for (let i = 0; i < samples.length; i++) {
        samples[i] =
          amplitude * Math.sin((2 * Math.PI * 500 * i) / browser.rate)
      }
      const nothing = new Float32Array(samples.length)
      for (let at = 0; at < ms; at += stepMs) {
        for (const context of browser.contexts) {
          const { node, track } = context
          if (context.state !== "running" || track?.readyState !== "live") {
            continue
          }
          node?.processor.process([[track.muted ? nothing : samples]])
        }
      }
    },
  }

  class Context extends EventTarget implements FakeContext {
    state = "suspended"
    sampleRate = browser.rate
    destination = {}
    node: { processor: Processor } | null = null
    track: FakeTrack | null = null
    audioWorklet = { addModule: browser.addModule }
    constructor() {
      super()
      browser.contexts.push(this)
    }
    private become(state: string) {
      this.state = state
      this.dispatchEvent(new Event("statechange"))
    }
    async resume() {
      if (!browser.canResume) throw new DOMException("no", "InvalidStateError")
      if (this.state !== "running") this.become("running")
    }
    suspend() {
      this.become("suspended")
    }
    async close() {
      this.become("closed")
    }
    createMediaStreamSource(stream: MediaStream) {
      this.track = stream.getAudioTracks()[0] as unknown as FakeTrack
      return { connect() {}, disconnect() {} }
    }
  }

  class WorkletNode {
    port: Port
    processor: Processor
    constructor(context: Context) {
      const inner: Port = {
        onmessage: null,
        postMessage: (data) => this.port.onmessage?.({ data }),
      }
      this.port = {
        onmessage: null,
        postMessage: (data) => inner.onmessage?.({ data }),
      }
      this.processor = loadProcessor(context.sampleRate, inner)
      context.node = this
    }
    connect() {}
    disconnect() {}
  }

  vi.stubGlobal("AudioContext", Context)
  vi.stubGlobal("AudioWorkletNode", WorkletNode)
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: Object.assign(new EventTarget(), {
      getUserMedia: browser.getUserMedia,
      enumerateDevices: async () =>
        browser.devices.map(({ deviceId, label }) => ({
          kind: "audioinput",
          deviceId: browser.named ? deviceId : "",
          label: browser.named ? label : "",
        })),
    }),
  })
  return browser
}

export type FakeBrowser = ReturnType<typeof fakeBrowser>

/** Lets everything run that waits for nothing but promises. */
export async function settled(): Promise<void> {
  for (let i = 0; i < 200; i++) await Promise.resolve()
}
