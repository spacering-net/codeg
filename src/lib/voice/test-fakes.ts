// Stand-ins for the microphone and the backend, for the tests here.

import type {
  CaptureLimit,
  CaptureStarted,
  CapturedAudio,
  InterruptReason,
  Unsubscribe,
  VoiceCapture,
} from "./capture"
import {
  SAMPLE_RATE,
  type MicProblem,
  type VoiceAppendResult,
  type VoiceErrorCode,
  type VoicePolishRequest,
  type VoiceSettings,
  type VoiceStartParams,
  type VoiceStartResult,
  type VoiceStatus,
  type VoiceTranscript,
} from "./types"

/** A command error as the backend words it. */
export function voiceError(code: VoiceErrorCode) {
  return { code: "x", message: code, i18n_key: `voice.${code}` }
}

export class FakeMicError extends Error {
  constructor(readonly problem: MicProblem) {
    super(problem)
  }
}

/** A microphone the test opens and speaks into. */
export class FakeCapture implements VoiceCapture {
  static all: FakeCapture[] = []
  static get last(): FakeCapture {
    return FakeCapture.all[FakeCapture.all.length - 1]
  }

  stopped = false
  cancelled = false
  /** What `stop` says besides the samples. */
  result: { interrupted?: boolean; silent?: boolean } = {}
  /** `stop` waits for this. */
  lastWord: Promise<void> = Promise.resolve()

  private samples = new Int16Array(0)
  private readonly opening: Promise<CaptureStarted>
  private opened!: (started: CaptureStarted) => void
  private refused!: (error: unknown) => void
  private readonly chunk = new Set<(pcm: Int16Array, offset: number) => void>()
  private readonly level = new Set<(level: number) => void>()
  private readonly gone = new Set<(reason: InterruptReason) => void>()
  private readonly limit = new Set<(limit: CaptureLimit) => void>()

  constructor() {
    this.opening = new Promise((resolve, reject) => {
      this.opened = resolve
      this.refused = reject
    })
    FakeCapture.all.push(this)
  }

  open(started: Partial<CaptureStarted> = {}): void {
    this.opened({ label: "Built-in", fellBack: false, ...started })
  }
  refuse(problem: MicProblem): void {
    this.refused(new FakeMicError(problem))
  }
  /** Records; every sample is its own place, to tell them apart. */
  hear(seconds: number): void {
    const offset = this.samples.length
    const next = new Int16Array(offset + seconds * SAMPLE_RATE)
    next.set(this.samples)
    for (let i = offset; i < next.length; i++) next[i] = i % 30_000
    this.samples = next
    this.chunk.forEach((cb) => cb(next.subarray(offset), offset))
    this.level.forEach((cb) => cb(0.5))
  }
  loseDevice(): void {
    this.result = { interrupted: true }
    this.gone.forEach((cb) => cb("device_lost"))
  }
  reachLimit(limit: CaptureLimit): void {
    this.limit.forEach((cb) => cb(limit))
  }

  start(): Promise<CaptureStarted> {
    return this.opening
  }
  async stop(): Promise<CapturedAudio> {
    this.stopped = true
    await this.lastWord
    return {
      pcm: this.samples,
      interrupted: false,
      silent: false,
      ...this.result,
    }
  }
  cancel(): void {
    if (!this.stopped) this.cancelled = true
  }
  pcm(): Int16Array {
    return this.samples
  }
  onChunk(cb: (pcm: Int16Array, offset: number) => void): Unsubscribe {
    this.chunk.add(cb)
    return () => this.chunk.delete(cb)
  }
  onLevel(cb: (level: number) => void): Unsubscribe {
    this.level.add(cb)
    return () => this.level.delete(cb)
  }
  onInterrupted(cb: (reason: InterruptReason) => void): Unsubscribe {
    this.gone.add(cb)
    return () => this.gone.delete(cb)
  }
  onLimit(cb: (limit: CaptureLimit) => void): Unsubscribe {
    this.limit.add(cb)
    return () => this.limit.delete(cb)
  }
}

/** The backend, as far as recordings go. */
export class FakeBackend {
  offline = false
  live = true
  /** The recognition of a recording whose audio is all here. */
  recognize: () => Promise<VoiceTranscript> = () =>
    Promise.resolve({ text: "hello world", language: "en" })
  /** Why nothing can be recognized. */
  refusal: VoiceErrorCode | null = null
  prepare: () => Promise<void> = () => Promise.resolve()
  polish: (request: VoicePolishRequest) => Promise<{ text: string }> = () =>
    Promise.resolve({ text: "Hello, world." })

  settings: VoiceSettings = fakeSettings()
  status: VoiceStatus = fakeStatus()

  readonly starts: VoiceStartParams[] = []
  /** The recordings' samples, by session. */
  readonly sessions = new Map<string, number[]>()
  readonly pieces: { sessionId: string; offset: number; length: number }[] = []
  readonly finishes: string[] = []
  readonly cancelled: string[] = []
  readonly polishes: VoicePolishRequest[] = []
  /** The folder of each session prepared. */
  readonly polishesPrepared: (string | null)[] = []

  private reached(): void {
    if (this.offline) throw new TypeError("Failed to fetch")
  }

  readonly api = {
    voiceGetSettings: async () => this.settings,
    voiceGetStatus: async () => this.status,
    voicePrepare: async () => {
      if (this.refusal) throw voiceError(this.refusal)
      await this.prepare()
    },
    voiceStart: async (params: VoiceStartParams): Promise<VoiceStartResult> => {
      this.reached()
      if (this.refusal) throw voiceError(this.refusal)
      this.starts.push(params)
      const sessionId = `s${this.starts.length}`
      this.sessions.set(sessionId, [])
      return { sessionId, live: this.live }
    },
    voiceAppend: async (
      { sessionId, offset }: { sessionId: string; offset: number },
      pcm: Int16Array
    ): Promise<VoiceAppendResult> => {
      this.reached()
      const samples = this.sessions.get(sessionId)
      if (!samples) throw voiceError("session_gone")
      this.pieces.push({ sessionId, offset, length: pcm.length })
      if (offset <= samples.length) {
        for (let i = samples.length - offset; i < pcm.length; i++) {
          samples.push(pcm[i])
        }
      }
      const partial = { stable: `${samples.length}`, tail: "" }
      return {
        expectedOffset: samples.length,
        partial: this.live ? partial : null,
      }
    },
    voiceFinish: async ({
      sessionId,
      totalSamples,
    }: {
      sessionId: string
      totalSamples: number
    }): Promise<VoiceTranscript> => {
      this.reached()
      const samples = this.sessions.get(sessionId)
      if (!samples) throw voiceError("session_gone")
      if (samples.length < totalSamples) throw voiceError("audio_incomplete")
      this.finishes.push(sessionId)
      return this.recognize()
    },
    voiceCancel: async (id: string) => {
      this.cancelled.push(id)
      this.sessions.delete(id)
    },
    voicePolishPrepare: async (folderPath: string | null) => {
      this.reached()
      return { polishId: `p${this.polishesPrepared.push(folderPath)}` }
    },
    voicePolish: (request: VoicePolishRequest) => {
      this.polishes.push(request)
      return this.polish(request)
    },
    onVoiceModel: async () => () => {},
    onVoiceSettings: async () => () => {},
  }
}

export function fakeSettings(
  changes: Partial<VoiceSettings> = {}
): VoiceSettings {
  return {
    enabled: true,
    engine: "local",
    local: { modelId: "nano", gpu: true, idleMinutes: 5 },
    cloud: { providerId: null, model: "" },
    language: null,
    removeFillers: true,
    terms: [],
    polish: {
      enabled: false,
      agent: null,
      instructions: "",
      consentedAgent: null,
    },
    ...changes,
  }
}

export function fakeStatus(changes: Partial<VoiceStatus> = {}): VoiceStatus {
  return {
    engine: "local",
    ready: true,
    problem: null,
    engineInstalled: true,
    gpuExpected: false,
    loaded: null,
    models: [],
    cloud: null,
    ...changes,
  }
}

export function deferred<T = void>() {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((yes, no) => {
    resolve = yes
    reject = no
  })
  return { promise, resolve, reject }
}
