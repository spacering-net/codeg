import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { EventEnvelope } from "./types"
import {
  playEventSound,
  playSoundEvent,
  previewTone,
  primeNotificationSoundOutput,
  resetNotificationSoundStateForTests,
  soundEventIdForEnvelope,
  withEventSoundsSuppressed,
} from "./notification-sound"
import {
  DEFAULT_NOTIFICATION_SOUND_PREFS,
  saveNotificationSoundPrefs,
  type NotificationSoundPrefs,
} from "./notification-sound-prefs"

// ── Web Audio stub ──
// jsdom ships no AudioContext. This records how many oscillators were actually
// started, which is what "a cue played" means for these tests.

let startedOscillators = 0

class FakeAudioParam {
  value = 0
  setValueAtTime() {
    return this
  }
  linearRampToValueAtTime() {
    return this
  }
  exponentialRampToValueAtTime() {
    return this
  }
}

/**
 * The engine's audio output state, so a test can model the autoplay policy:
 * `"running"` is the permissive engine, `"suspended"` the one that only opens
 * output from inside a user gesture.
 */
let audioState: "running" | "suspended" = "running"
/** When true, `resume()` rejects and leaves output closed. */
let resumeRejects = false
let contextsCreated = 0
/** Notes started and not yet stopped — a cue still audible, in other words. */
let liveOscillators = 0
let stateListeners: Array<() => void> = []

/** The fake audio clock, frozen — nothing here needs time to advance. */
const FAKE_CURRENT_TIME = 0

class FakeAudioContext {
  currentTime = FAKE_CURRENT_TIME
  destination = {}
  constructor() {
    contextsCreated += 1
  }
  get state() {
    return audioState
  }
  addEventListener(type: string, listener: () => void) {
    if (type === "statechange") stateListeners.push(listener)
  }
  createOscillator() {
    let live = false
    return {
      type: "sine",
      frequency: { value: 0 },
      onended: null as (() => void) | null,
      connect: () => {},
      disconnect: () => {},
      start: () => {
        startedOscillators += 1
        liveOscillators += 1
        live = true
      },
      // Mirrors the real contract: `stop(when)` with a future time only
      // *schedules* the end, so the note stays audible until then. A bare
      // `stop()` — what cancellation uses — ends it now. The fake clock never
      // advances past FAKE_CURRENT_TIME, so a scheduled end never arrives.
      stop: (when?: number) => {
        if (!live) return
        if (when !== undefined && when > FAKE_CURRENT_TIME) return
        live = false
        liveOscillators -= 1
      },
    }
  }
  createGain() {
    return {
      gain: new FakeAudioParam(),
      connect: () => {},
      disconnect: () => {},
    }
  }
  resume() {
    if (resumeRejects) return Promise.reject(new Error("blocked"))
    setOutputState("running")
    return Promise.resolve()
  }
}

/** Flip the engine's output state and notify, the way a real context does. */
function setOutputState(next: "running" | "suspended") {
  if (audioState === next) return
  audioState = next
  for (const listener of [...stateListeners]) listener()
}

function installAudioStub() {
  ;(window as unknown as { AudioContext: unknown }).AudioContext =
    FakeAudioContext
}

/** Fire a real user gesture and let the resulting resume promise settle. */
async function userGesture() {
  window.dispatchEvent(new Event("pointerdown"))
  await vi.advanceTimersByTimeAsync(0)
}

function envelope(payload: Record<string, unknown>): EventEnvelope {
  return { seq: 1, connection_id: "conn-a", ...payload } as EventEnvelope
}

const TURN_COMPLETE = envelope({
  type: "turn_complete",
  session_id: "s",
  stop_reason: "end_turn",
})

function configure(patch: Partial<NotificationSoundPrefs>) {
  saveNotificationSoundPrefs({
    ...DEFAULT_NOTIFICATION_SOUND_PREFS,
    enabled: true,
    ...patch,
  })
  // Drop the module's cached copy so the next call reads what was just stored.
  resetNotificationSoundStateForTests()
}

describe("soundEventIdForEnvelope", () => {
  it("maps the events the chat channels push", () => {
    expect(soundEventIdForEnvelope(TURN_COMPLETE)).toBe("turn_complete")
    expect(
      soundEventIdForEnvelope(
        envelope({ type: "error", message: "boom", agent_type: "claude_code" })
      )
    ).toBe("error")
    expect(
      soundEventIdForEnvelope(
        envelope({ type: "user_prompt_sent", text_preview: "hi" })
      )
    ).toBe("user_prompt_sent")
  })

  it("only counts a real end of turn", () => {
    // Mirrors the backend feed: intermediate completions (cancel, refusal…)
    // also arrive as turn_complete and must stay silent.
    expect(
      soundEventIdForEnvelope(
        envelope({
          type: "turn_complete",
          session_id: "s",
          stop_reason: "cancelled",
        })
      )
    ).toBeNull()
  })

  it("takes a failed turn for an error, however its agent ended it", () => {
    for (const stop_reason of ["end_turn", "rejected"]) {
      expect(
        soundEventIdForEnvelope(
          envelope({
            type: "turn_complete",
            session_id: "s",
            stop_reason,
            failure: "You've hit your limit",
          })
        )
      ).toBe("error")
    }
  })

  it("waits for the sub-agents a turn left at work", () => {
    expect(
      soundEventIdForEnvelope(
        envelope({
          type: "turn_complete",
          session_id: "s",
          stop_reason: "end_turn",
          agents_at_work: true,
        })
      )
    ).toBeNull()
    expect(
      soundEventIdForEnvelope(
        envelope({ type: "background_work_ended", agent_type: "claude_code" })
      )
    ).toBe("turn_complete")
  })

  it("ignores events with no cue", () => {
    expect(
      soundEventIdForEnvelope(envelope({ type: "selectors_ready" }))
    ).toBeNull()
  })
})

describe("playEventSound", () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date("2026-08-08T10:00:00Z"))
    localStorage.clear()
    startedOscillators = 0
    liveOscillators = 0
    contextsCreated = 0
    stateListeners = []
    audioState = "running"
    resumeRejects = false
    installAudioStub()
    resetNotificationSoundStateForTests()
  })

  afterEach(() => {
    vi.useRealTimers()
    resetNotificationSoundStateForTests()
  })

  it("stays silent while the master switch is off", () => {
    saveNotificationSoundPrefs(DEFAULT_NOTIFICATION_SOUND_PREFS)
    resetNotificationSoundStateForTests()

    expect(playEventSound(TURN_COMPLETE)).toBe(false)
    expect(startedOscillators).toBe(0)
  })

  it("plays the configured tone once enabled", () => {
    configure({})

    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    expect(startedOscillators).toBeGreaterThan(0)
  })

  it("stays silent for an event whose tone is none", () => {
    // user_prompt_sent ships as `none`: it fires on the user's own action.
    configure({})

    expect(
      playEventSound(envelope({ type: "user_prompt_sent", text_preview: "hi" }))
    ).toBe(false)
    expect(startedOscillators).toBe(0)
  })

  it("plays the tone of an event named directly", () => {
    // How an open request is announced: it isn't an ACP envelope.
    configure({})

    expect(playSoundEvent("question_request")).toBe(true)
    expect(startedOscillators).toBeGreaterThan(0)
  })

  it("collapses a burst of the same event into one cue", () => {
    configure({})

    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    vi.advanceTimersByTime(500)
    expect(playEventSound(TURN_COMPLETE)).toBe(false)
    // Past the cooldown the next one rings again.
    vi.advanceTimersByTime(2000)
    expect(playEventSound(TURN_COMPLETE)).toBe(true)
  })

  it("does not stack two different events into a chord", () => {
    // A request answered at once ends its turn right after.
    configure({})

    expect(playSoundEvent("permission_request")).toBe(true)
    expect(playEventSound(TURN_COMPLETE)).toBe(false)
    vi.advanceTimersByTime(300)
    expect(playEventSound(TURN_COMPLETE)).toBe(true)
  })

  it("stays silent while replaying history", () => {
    configure({})

    const played = withEventSoundsSuppressed(() =>
      playEventSound(TURN_COMPLETE)
    )
    expect(played).toBe(false)
    expect(startedOscillators).toBe(0)
    // Suppression is scoped to the call, not sticky.
    expect(playEventSound(TURN_COMPLETE)).toBe(true)
  })

  it("honours the background-only gate", () => {
    configure({ onlyWhenUnfocused: true })
    const hasFocus = vi.spyOn(document, "hasFocus").mockReturnValue(true)

    expect(playEventSound(TURN_COMPLETE)).toBe(false)

    hasFocus.mockReturnValue(false)
    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    hasFocus.mockRestore()
  })

  it("stays silent at zero volume", () => {
    configure({ volume: 0 })

    expect(playEventSound(TURN_COMPLETE)).toBe(false)
    expect(startedOscillators).toBe(0)
  })

  // ── Autoplay policy ──
  // Engines that only open audio from inside a user gesture are the whole
  // reason for the unlock machinery: `currentTime` is frozen while a context
  // is suspended, so anything scheduled then fires whenever it finally
  // resumes — on the user's next click, long after the turn it belonged to.

  it("schedules nothing while audio output is still closed", async () => {
    audioState = "suspended"
    configure({})

    expect(playEventSound(TURN_COMPLETE)).toBe(false)
    expect(startedOscillators).toBe(0)

    // No cooldown was spent on the cue nobody heard, so the next event after
    // the unlock rings rather than being swallowed as a "repeat".
    await userGesture()
    expect(audioState).toBe("running")
    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    expect(startedOscillators).toBeGreaterThan(0)
  })

  it("opens output on a gesture that happens before the first event", async () => {
    // The workspace arms this on mount; an ordinary click then unlocks audio
    // ahead of any agent event, so the session's first cue is not lost.
    audioState = "suspended"
    configure({})
    const teardown = primeNotificationSoundOutput()

    await userGesture()
    expect(contextsCreated).toBe(1)
    expect(audioState).toBe("running")

    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    expect(startedOscillators).toBeGreaterThan(0)
    teardown()
  })

  it("keeps retrying after a gesture whose resume was refused", async () => {
    // A one-shot listener would burn the unlock on the first failed attempt
    // and leave the window permanently silent.
    audioState = "suspended"
    resumeRejects = true
    configure({})
    const teardown = primeNotificationSoundOutput()

    await userGesture()
    expect(audioState).toBe("suspended")
    expect(playEventSound(TURN_COMPLETE)).toBe(false)

    resumeRejects = false
    await userGesture()
    expect(audioState).toBe("running")
    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    teardown()
  })

  it("creates no audio context while sounds are disabled", async () => {
    audioState = "suspended"
    saveNotificationSoundPrefs(DEFAULT_NOTIFICATION_SOUND_PREFS)
    resetNotificationSoundStateForTests()
    const teardown = primeNotificationSoundOutput()

    await userGesture()
    expect(contextsCreated).toBe(0)
    teardown()
  })

  it("silences a cue that output closure interrupted", async () => {
    // `alert` is three pulses over ~0.4s. If the OS takes audio away after the
    // first (a call, a backgrounded tab), the rest must not surface on resume.
    configure({
      tones: {
        ...DEFAULT_NOTIFICATION_SOUND_PREFS.tones,
        turn_complete: "alert",
      },
    })

    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    expect(liveOscillators).toBeGreaterThan(0)

    setOutputState("suspended")
    expect(liveOscillators).toBe(0)
  })

  it("re-arms the unlock the moment output closes, not at the next event", async () => {
    // Backgrounding is exactly when the cue matters, so returning to the
    // window must reopen output on its own — waiting for an event to notice
    // would spend that event discovering the problem.
    configure({})
    expect(playEventSound(TURN_COMPLETE)).toBe(true)

    setOutputState("suspended")
    await userGesture()
    expect(audioState).toBe("running")

    vi.advanceTimersByTime(2000)
    startedOscillators = 0
    expect(playEventSound(TURN_COMPLETE)).toBe(true)
    expect(startedOscillators).toBeGreaterThan(0)
  })

  it("previews from a gesture even when the context starts suspended", async () => {
    // The preview button IS the gesture, so unlike an event cue it may wait
    // for `resume()` and play once output opens.
    audioState = "suspended"
    configure({})

    expect(previewTone("chime", 0.6)).toBe(true)
    await vi.advanceTimersByTimeAsync(0)
    expect(startedOscillators).toBeGreaterThan(0)
  })

  it("picks up a preference change without a reload", () => {
    configure({})
    expect(playEventSound(TURN_COMPLETE)).toBe(true)

    // Settings window turns it off; the storage notification invalidates the
    // player's cached copy in this window.
    saveNotificationSoundPrefs({
      ...DEFAULT_NOTIFICATION_SOUND_PREFS,
      enabled: false,
    })
    vi.advanceTimersByTime(5000)
    expect(playEventSound(TURN_COMPLETE)).toBe(false)
  })
})
