// The page's one dictation: records, sends the audio while it comes in, and
// turns it into text.
//
// Only one composer records at a time, but the one before it may still be
// waiting for its text. So each dictation is an object of its own, and what
// they share — the microphone, and the backend's one open recording per page —
// is taken in turn.

import { isMobileShell, looksLikeTouchDevice } from "@/lib/mobile-ui"
import { randomUUID } from "@/lib/utils"

import {
  voiceAppend,
  voiceCancel,
  voiceErrorCode,
  voiceFinish,
  voicePolish,
  voicePolishPrepare,
  voicePrepare,
  voiceStart,
} from "./api"
import {
  createVoiceCapture,
  MicError,
  micProblemNow,
  type CapturedAudio,
  type CaptureLimit,
  type Unsubscribe,
  type VoiceCapture,
} from "./capture"
import {
  canStart,
  discardAction,
  IDLE_SESSION,
  isUnderWay,
  maySend,
  reduceSession,
  type SessionEvent,
  type SessionState,
} from "./session"
import { refreshVoice, useVoiceStore } from "./store"
import { cleanTranscript } from "./text"
import {
  MAX_CHUNK_SAMPLES,
  SAMPLE_RATE,
  type VoiceErrorCode,
  type VoiceProblem,
  type VoiceTranscript,
} from "./types"

/** Ends a recording nobody speaks into. Also with the shortcut held down,
 *  where a minute of silence means the same. */
const SILENCE_LIMIT_MS = 60_000
/** Audio is sent about once a second. */
const UPLOAD_SAMPLES = SAMPLE_RATE
/** 160 KB at most: slower than this, the connection is dead. */
const APPEND_TIMEOUT_MS = 30_000
const RETRY_FIRST_MS = 500
const RETRY_MOST_MS = 8_000
/** Tries again after the recording ended, about 15 s. While it goes on there
 *  is no limit: the audio is kept and the person is still speaking. */
const RETRIES_AFTER_END = 5
/** How long after its start a recording looks again whether the page is
 *  hidden: Android hides it while asking for the microphone. */
const HIDDEN_RECHECK_MS = 1_000

/** Why nothing can be recorded that the first-use panel helps with. */
const NEEDS_SETUP: readonly VoiceErrorCode[] = [
  "not_configured",
  "engine_missing",
  "model_missing",
]

export type DictationNotice =
  /** The chosen microphone is not there; this one was taken. */
  | { kind: "micFellBack"; label: string }
  | { kind: "silent" }
  | { kind: "limit"; limit: CaptureLimit }
  | { kind: "interrupted" }
  | { kind: "cutShort" }
  | { kind: "notSent" }
  | { kind: "polishFailed"; timedOut: boolean }

/** The composer a dictation is for. */
export interface DictationRequest {
  uiLocale: string
  hints: string[]
  /** The project folder it is in, if any. */
  folderPath: string | null
  /** The text around the place the dictation goes to. */
  context(): { before: string; after: string }
  /** Puts the text where it belongs. `true`: into an editor, where the
   *  person sees it. */
  deliver(text: string, left: boolean): Promise<boolean>
  notice(notice: DictationNotice): void
  /** It failed with its composer no longer here to say so. */
  failedAway(problem: VoiceProblem, again: RetryOrDiscard | null): void
  /** Nothing was recorded: there is no working engine yet. */
  needsSetup(): void
  /** The place in the editor is not needed any more. May come twice. */
  release(): void
}

export interface RetryOrDiscard {
  retry: () => void
  discard: () => void
}

const NOTHING = new Int16Array(0)

type PolishPrepared = { polishId: string } | { error: unknown }

/** Thrown by a step whose dictation has ended or failed meanwhile. */
class Superseded extends Error {}

/** See `now_cloud`. */
class NowCloud extends Error {}

// ── what the page's dictations share ────────────────────────────────────────

let clientId: string | null = null
let lastId = 0
/** The dictation that records or is about to. */
let recorder: Dictation | null = null

/** Makes `next` the one that records, and gives back the one that did. */
function takeMicrophone(next: Dictation): Dictation | null {
  const previous = recorder
  recorder = next
  return previous
}

/** Settles when the microphone last opened is closed. */
let microphone: Promise<void> | null = null
/** Settles when the backend is done with the recordings begun so far. */
let turns: Promise<void> = Promise.resolve()

/** Returns what to call when it is closed. */
function holdMicrophone(): () => void {
  let release = () => {}
  const held = new Promise<void>((resolve) => {
    release = resolve
  })
  microphone = held
  return () => {
    if (microphone === held) microphone = null
    release()
  }
}

/**
 * The backend ends a page's open recording when the page begins another, so
 * one waits until the text of the one before is there. Its audio is kept
 * meanwhile. Resolves with what ends the turn.
 */
async function takeTurn(): Promise<() => void> {
  const before = turns
  let end = () => {}
  turns = new Promise<void>((resolve) => {
    end = resolve
  })
  await before
  return end
}

function cancelQuietly(id: string): void {
  void voiceCancel(id).catch(() => {})
}

function preparePolish(
  folderPath: string | null
): Promise<PolishPrepared> | null {
  if (!useVoiceStore.getState().settings?.polish.enabled) return null
  return voicePolishPrepare(folderPath).catch((error: unknown) => ({ error }))
}

// ── one dictation ───────────────────────────────────────────────────────────

class Dictation {
  state: SessionState = IDLE_SESSION

  private capture: VoiceCapture | null = null
  private closeMicrophone = () => {}
  private stopWatchingPage = () => {}
  private interrupted = false
  private limit: CaptureLimit | null = null
  /** The whole recording, once it ended. */
  private captured: CapturedAudio | null = null

  private sessionId: string | null = null
  /** The backend took this recording at least once. */
  private accepted = false
  private live = false
  /** It was begun with recognition on this machine: it does not go to the
   *  cloud unless the person tries again, knowing that. */
  private onlyLocal = false
  /** Samples the backend has. */
  private sent = 0
  private calls = new AbortController()
  private waiting: { until: () => boolean; go: () => void } | null = null

  private polish: Promise<PolishPrepared> | null = null
  private skip: (() => void) | null = null

  private pendingSend: (() => void) | null = null
  /** A send was asked for and dropped: to be told once the text is in. */
  private sendDropped = false
  private delivering = false
  private left = false
  /** The text around the place, once the composer is gone. */
  private place: { before: string; after: string } | null = null

  constructor(
    private readonly request: DictationRequest,
    /** Cleared when the composer leaves it. */
    private onChange: (() => void) | null,
    private readonly onLevel: (level: number) => void
  ) {}

  begin(): void {
    const id = ++lastId
    this.dispatch({ type: "start", id })
    const problem = micProblemNow()
    if (problem) {
      this.fail(id, problem)
      return
    }
    this.onlyLocal = useVoiceStore.getState().settings?.engine === "local"
    takeMicrophone(this)?.giveWay()
    void this.record(id, microphone)
    void this.recognize(id)
    // Loading the model may fail long before the first piece of text would.
    void voicePrepare().catch((error: unknown) => {
      const { phase } = this.state
      if (!this.isCurrent(id)) return
      if (phase !== "starting" && phase !== "recording") return
      const code = voiceErrorCode(error)
      if (code && code !== "cancelled") this.recognitionFailed(id, error)
    })
  }

  /** Ends the recording; the text follows. */
  finish(): void {
    const { id, phase } = this.state
    this.dispatch({ type: "finish", id })
    if (phase === "recording") void this.endRecording(id)
  }

  discard(): void {
    const action = discardAction(this.state.phase)
    if (action === "skipPolish") this.skipPolish()
    // Text on its way into the editor cannot be called back.
    else if (action === "throwAway" && !this.delivering) this.over()
  }

  skipPolish(): void {
    this.skip?.()
  }

  retry(): void {
    const { id, phase, canRetry, problem } = this.state
    if (phase !== "error" || !canRetry) return
    // Told where it goes now.
    if (problem === "now_cloud") this.onlyLocal = false
    const next = ++lastId
    this.dispatch({ type: "retry", id, next })
    this.calls = new AbortController()
    this.polish = preparePolish(this.request.folderPath)
    this.watchPage()
    void this.recognize(next)
  }

  /** `send` runs when the text is in. The first press counts: how and where
   *  to send are as they were then. */
  sendWhenDone(send: () => void): boolean {
    const { id, phase } = this.state
    if (!isUnderWay(phase)) return false
    this.pendingSend ??= send
    this.sendDropped = false
    this.dispatch({ type: "send", id })
    this.finish()
    return true
  }

  /** The person looks at something else, and the composer stays: the text
   *  still goes there, but nothing is sent unseen. */
  stepAside(): void {
    if (this.state.phase === "starting") {
      this.over()
      return
    }
    this.dropSend()
    this.finish()
  }

  /** What would be sent, or to where, is not what it was at the press. */
  dropSend(): void {
    if (!this.pendingSend) return
    this.pendingSend = null
    this.sendDropped = true
    this.dispatch({ type: "unsend", id: this.state.id })
  }

  /** The person went elsewhere: it goes on without its composer. */
  leave(): void {
    this.onChange = null
    this.left = true
    const { phase, canRetry } = this.state
    if (phase === "idle") return
    // Nothing said yet, or an error that was shown and leads nowhere.
    if (phase === "starting" || (phase === "error" && !canRetry)) {
      this.over()
      return
    }
    this.place = this.request.context()
    this.request.release()
    if (phase === "error") this.reportFailure()
    else this.finish()
  }

  /** Another composer begins to record. */
  private giveWay(): void {
    if (this.state.phase === "starting") this.over()
    else this.finish()
  }

  private dispatch(event: SessionEvent): void {
    const next = reduceSession(this.state, event)
    if (next === this.state) return
    this.state = next
    this.onChange?.()
  }

  /** Whether what attempt `id` brings still counts. */
  private isCurrent(id: number): boolean {
    return this.state.id === id && isUnderWay(this.state.phase)
  }

  private check(id: number): void {
    if (!this.isCurrent(id)) throw new Superseded()
  }

  // ── the microphone ──

  private async record(id: number, before: Promise<void> | null) {
    // Two open microphones take the sound from each other on some systems.
    if (before) {
      await before
      if (!this.isCurrent(id)) return
    }
    this.closeMicrophone = holdMicrophone()
    const capture = createVoiceCapture()
    this.capture = capture
    capture.onChunk(() => this.poke())
    capture.onLevel(this.onLevel)
    capture.onInterrupted(() => {
      this.interrupted = true
      this.finish()
    })
    capture.onLimit((limit) => {
      this.limit = limit
      this.finish()
    })
    try {
      const started = await capture.start({ silenceLimitMs: SILENCE_LIMIT_MS })
      if (!this.isCurrent(id)) return
      if (started.fellBack) {
        this.request.notice({ kind: "micFellBack", label: started.label })
      }
    } catch (error) {
      this.fail(id, error instanceof MicError ? error.problem : "mic_busy")
      return
    }
    this.dispatch({ type: "recording", id, at: Date.now() })
    this.watchPage()
    if (this.state.phase !== "recording") void this.endRecording(id)
  }

  /** A phone that is locked or shows another app takes the microphone away:
   *  what was said until then is recognized. Until the text is in, nothing is
   *  sent unseen either. */
  private watchPage(): void {
    if (!isMobileShell() && !looksLikeTouchDevice()) return
    const look = () => {
      if (document.visibilityState === "hidden") this.stepAside()
    }
    document.addEventListener("visibilitychange", look)
    const timer = setTimeout(look, HIDDEN_RECHECK_MS)
    this.stopWatchingPage = () => {
      clearTimeout(timer)
      document.removeEventListener("visibilitychange", look)
    }
  }

  private async endRecording(id: number): Promise<void> {
    const { capture } = this
    if (!capture) return
    if (recorder === this) recorder = null
    // Now, so that the agent starts while the words are being recognized.
    this.polish = preparePolish(this.request.folderPath)
    let captured: CapturedAudio
    try {
      captured = await capture.stop()
    } catch {
      captured = { pcm: capture.pcm(), interrupted: true, silent: false }
    }
    this.closeMicrophone()
    if (!this.isCurrent(id)) return
    this.interrupted ||= captured.interrupted
    if (captured.silent) {
      this.over()
      this.request.notice({ kind: "silent" })
      return
    }
    if (this.limit) this.request.notice({ kind: "limit", limit: this.limit })
    this.captured = captured
    this.poke()
  }

  // ── the audio to the backend, and its text back ──

  private async recognize(id: number): Promise<void> {
    const endTurn = await takeTurn()
    let transcript: VoiceTranscript
    try {
      this.check(id)
      transcript = await this.transcribe(id)
      this.sessionId = null
    } catch (error) {
      if (this.isCurrent(id)) this.recognitionFailed(id, error)
      return
    } finally {
      endTurn()
    }
    await this.complete(id, transcript)
  }

  private async transcribe(id: number): Promise<VoiceTranscript> {
    let lost = 0
    for (;;) {
      try {
        const sessionId = this.sessionId ?? (await this.open(id))
        const totalSamples = await this.upload(id, sessionId)
        const { signal } = this.calls
        return await this.reach(id, () =>
          voiceFinish({ sessionId, totalSamples }, { signal })
        )
      } catch (error) {
        this.check(id)
        const code = voiceErrorCode(error)
        if (code !== "session_gone" && code !== "audio_incomplete") throw error
        // The server restarted, or forgot it while the phone slept: again,
        // with the audio at hand.
        if (this.captured && ++lost > RETRIES_AFTER_END) throw error
        this.forgetSession()
        await this.wait(() => !this.isCurrent(id), RETRY_FIRST_MS)
        this.check(id)
      }
    }
  }

  private async open(id: number): Promise<string> {
    clientId ??= randomUUID()
    const params = { clientId, hints: this.request.hints }
    const { sessionId, live } = await this.reach(id, async () => {
      const started = await voiceStart(params)
      if (!this.isCurrent(id)) cancelQuietly(started.sessionId)
      return started
    })
    // Nothing of what was said has been passed on yet.
    if (this.onlyLocal && !live) {
      cancelQuietly(sessionId)
      void refreshVoice().catch(() => {})
      throw new NowCloud()
    }
    this.onlyLocal ||= live
    this.sessionId = sessionId
    this.accepted = true
    this.live = live
    this.sent = 0
    return sessionId
  }

  /** Sends what comes in until the recording has ended and all of it is
   *  there. Returns its length. */
  private async upload(id: number, sessionId: string): Promise<number> {
    let stuck = 0
    for (;;) {
      const audio = this.audio()
      if (this.sent < audio.length && this.hasEnoughToSend()) {
        const from = this.sent
        const piece = audio.subarray(from, from + MAX_CHUNK_SAMPLES)
        const answer = await this.reach(id, () =>
          this.append(sessionId, from, piece)
        )
        // Less than what was sent: a piece is missing, go on from there.
        this.sent = Math.min(answer.expectedOffset, audio.length)
        if (this.live && answer.partial) {
          this.dispatch({ type: "partial", id, partial: answer.partial })
        }
        if (this.sent > from) {
          stuck = 0
        } else {
          if (++stuck > RETRIES_AFTER_END) {
            this.forgetSession()
            throw new Error("The backend takes no more audio")
          }
          await this.wait(() => !this.isCurrent(id), RETRY_FIRST_MS)
          this.check(id)
        }
      } else if (this.captured) {
        return audio.length
      } else {
        await this.wait(() => !this.isCurrent(id) || this.hasEnoughToSend())
        this.check(id)
      }
    }
  }

  /** What was recorded so far. */
  private audio(): Int16Array {
    return this.captured?.pcm ?? this.capture?.pcm() ?? NOTHING
  }

  private hasEnoughToSend(): boolean {
    return (
      this.captured !== null ||
      this.audio().length - this.sent >= UPLOAD_SAMPLES
    )
  }

  private async append(sessionId: string, offset: number, pcm: Int16Array) {
    const { signal } = this.calls
    const call = new AbortController()
    const abort = () => call.abort()
    signal.addEventListener("abort", abort)
    const timer = setTimeout(abort, APPEND_TIMEOUT_MS)
    try {
      return await voiceAppend({ sessionId, offset }, pcm, {
        signal: call.signal,
      })
    } finally {
      clearTimeout(timer)
      signal.removeEventListener("abort", abort)
    }
  }

  /** Makes a call until it gets through (see {@link RETRIES_AFTER_END}). An
   *  answer of the backend's, good or bad, is one. */
  private async reach<T>(id: number, call: () => Promise<T>): Promise<T> {
    let wait = RETRY_FIRST_MS
    let failuresAfterEnd = 0
    for (;;) {
      this.check(id)
      try {
        const answer = await call()
        this.check(id)
        return answer
      } catch (error) {
        this.check(id)
        if (voiceErrorCode(error) !== null) throw error
        const ended = this.captured !== null
        if (ended && ++failuresAfterEnd > RETRIES_AFTER_END) throw error
        await this.wait(
          () => !this.isCurrent(id) || (!ended && this.captured !== null),
          wait
        )
        wait = Math.min(wait * 2, RETRY_MOST_MS)
      }
    }
  }

  /** Waits until `until` holds (looked at on every {@link poke}), at most
   *  `ms`. There is one waiter at a time. */
  private wait(until: () => boolean, ms?: number): Promise<void> {
    if (until()) return Promise.resolve()
    return new Promise((resolve) => {
      let timer: ReturnType<typeof setTimeout> | undefined
      const go = () => {
        clearTimeout(timer)
        this.waiting = null
        resolve()
      }
      if (ms !== undefined) timer = setTimeout(go, ms)
      this.waiting = { until, go }
    })
  }

  private poke(): void {
    if (this.waiting?.until()) this.waiting.go()
  }

  // ── the text ──

  private async complete(
    id: number,
    { text: heard, language, cutShort = false }: VoiceTranscript
  ): Promise<void> {
    const cleaned = await this.clean(heard, language, false)
    if (!this.isCurrent(id)) return
    if (!cleaned.trim()) {
      this.over()
      this.request.notice({ kind: "silent" })
      return
    }
    const text = await this.polished(id, cleaned, language)
    if (!this.isCurrent(id)) return

    this.delivering = true
    const inserted = await this.request.deliver(text, this.left)
    const { interrupted, left, pendingSend, sendDropped } = this
    // Before the send: the composer's own send asks again whether a dictation
    // is under way.
    this.over()
    if (inserted && interrupted) this.request.notice({ kind: "interrupted" })
    if (inserted && cutShort) this.request.notice({ kind: "cutShort" })
    const incomplete = interrupted || cutShort
    if (pendingSend && maySend({ text, incomplete, inserted, left })) {
      pendingSend()
    } else if (inserted && (pendingSend || sendDropped)) {
      this.request.notice({ kind: "notSent" })
    }
  }

  private clean(
    text: string,
    language: string | null,
    polished: boolean
  ): Promise<string> {
    const { settings } = useVoiceStore.getState()
    // Its tables are loaded when first needed, which can fail: the words as
    // they are, then.
    return cleanTranscript(text, {
      language,
      settingLanguage: settings?.language ?? null,
      uiLocale: this.request.uiLocale,
      removeFillers: settings?.removeFillers ?? true,
      terms: settings?.terms ?? [],
      modelId: settings?.engine === "local" ? settings.local.modelId : null,
      polished,
    }).catch(() => text)
  }

  /** The text as the agent rewrote it, or as it was when that is skipped,
   *  too slow, or fails. */
  private async polished(
    id: number,
    text: string,
    language: string | null
  ): Promise<string> {
    const { polish } = this
    if (!polish) return text
    let skipped = false
    const skip = new Promise<null>((resolve) => {
      this.skip = () => {
        skipped = true
        resolve(null)
      }
    })
    this.dispatch({ type: "polish", id })
    const answer = polish.then(async (prepared) => {
      if ("error" in prepared) throw prepared.error
      if (skipped) return null
      const { before, after } = this.place ?? this.request.context()
      const { polishId } = prepared
      return (await voicePolish({ polishId, text, before, after })).text
    })
    try {
      const polished = await Promise.race([answer, skip])
      if (polished === null) {
        this.dropPolish()
        return text
      }
      this.polish = null
      const cleaned = await this.clean(polished, language, true)
      return cleaned.trim() ? cleaned : text
    } catch (error) {
      this.polish = null
      if (this.isCurrent(id)) {
        const timedOut = voiceErrorCode(error) === "timed_out"
        this.request.notice({ kind: "polishFailed", timedOut })
      }
      return text
    } finally {
      this.skip = null
    }
  }

  // ── the ends ──

  private recognitionFailed(id: number, error: unknown): void {
    const code = voiceErrorCode(error)
    if (
      code !== null &&
      NEEDS_SETUP.includes(code) &&
      !this.accepted &&
      !this.captured &&
      // Without the settings read, the first words come before the answer. More
      // than that is worth keeping.
      this.audio().length < SAMPLE_RATE &&
      !this.left
    ) {
      void refreshVoice().catch(() => {})
      this.over()
      this.request.needsSetup()
      return
    }
    // The backend keeps a failed recording's answer: trying again takes a new
    // one. After a broken connection the text may be waiting there.
    if (code !== null) this.forgetSession()
    this.fail(id, error instanceof NowCloud ? "now_cloud" : (code ?? "network"))
  }

  /** Stops, keeping the audio for another try. */
  private fail(id: number, problem: VoiceProblem): void {
    if (!this.isCurrent(id)) return
    const pcm = this.audio()
    if (pcm.length > 0) {
      this.captured ??= { pcm, interrupted: this.interrupted, silent: false }
    }
    this.pendingSend = null
    this.sendDropped = false
    this.dispatch({
      type: "fail",
      id,
      problem,
      canRetry: this.captured !== null,
    })
    this.stopEverything()
    if (!this.state.canRetry) this.forgetSession()
    if (this.left) this.reportFailure()
  }

  private reportFailure(): void {
    const { problem, canRetry } = this.state
    if (problem === null) return
    this.request.failedAway(
      problem,
      canRetry
        ? { retry: () => this.retry(), discard: () => this.discard() }
        : null
    )
    if (!canRetry) this.over()
  }

  /** Done, or thrown away: nothing of it stays. */
  private over(): void {
    this.dispatch({ type: "end", id: this.state.id })
    this.stopEverything()
    this.forgetSession()
    this.captured = null
    this.pendingSend = null
    this.request.release()
  }

  private stopEverything(): void {
    if (recorder === this) recorder = null
    this.stopWatchingPage()
    // Nothing to do when it was stopped; closes one that is still opening.
    this.capture?.cancel()
    this.capture = null
    this.closeMicrophone()
    this.calls.abort()
    this.dropPolish()
    this.poke()
  }

  private forgetSession(): void {
    if (this.sessionId !== null) cancelQuietly(this.sessionId)
    this.sessionId = null
    this.sent = 0
  }

  private dropPolish(): void {
    void this.polish?.then((prepared) => {
      if ("polishId" in prepared) cancelQuietly(prepared.polishId)
    })
    this.polish = null
  }
}

// ── a composer's place for one ──────────────────────────────────────────────

/** The dictation of one composer, which may leave it behind. */
export class DictationSlot {
  private dictation: Dictation | null = null
  private readonly listeners = new Set<() => void>()
  private readonly levelListeners = new Set<(level: number) => void>()

  readonly subscribe = (listener: () => void): Unsubscribe => {
    this.listeners.add(listener)
    return () => this.listeners.delete(listener)
  }

  readonly getState = (): SessionState => this.dictation?.state ?? IDLE_SESSION

  readonly onLevel = (cb: (level: number) => void): Unsubscribe => {
    this.levelListeners.add(cb)
    return () => this.levelListeners.delete(cb)
  }

  readonly finish = (): void => this.dictation?.finish()
  readonly discard = (): void => this.dictation?.discard()
  readonly skipPolish = (): void => this.dictation?.skipPolish()
  readonly retry = (): void => this.dictation?.retry()
  readonly stepAside = (): void => this.dictation?.stepAside()
  readonly dropSend = (): void => this.dictation?.dropSend()

  canStart(): boolean {
    return canStart(this.getState())
  }

  start(request: DictationRequest): void {
    if (!this.canStart()) return
    this.dictation?.discard()
    const dictation = new Dictation(
      request,
      () => this.listeners.forEach((listener) => listener()),
      (level) => {
        if (this.dictation !== dictation) return
        this.levelListeners.forEach((cb) => cb(level))
      }
    )
    this.dictation = dictation
    dictation.begin()
  }

  sendWhenDone(send: () => void): boolean {
    return this.dictation?.sendWhenDone(send) ?? false
  }

  /** The composer shows something else now, or goes away. */
  leave(): void {
    const { dictation } = this
    if (!dictation) return
    this.dictation = null
    dictation.leave()
    this.listeners.forEach((listener) => listener())
  }
}

/** Forgets everything: for tests. */
export function resetVoiceControllerForTests(): void {
  clientId = null
  recorder = null
  microphone = null
  turns = Promise.resolve()
}
