// The states a dictation goes through, as pure functions. Every step of the
// recording, the recognition and the polish reports back as an event carrying
// the number of the attempt it belongs to; what an earlier attempt still
// answers changes nothing.

import type { VoicePartial, VoiceProblem } from "./types"

export type VoicePhase =
  | "idle"
  | "starting"
  | "recording"
  | "transcribing"
  | "polishing"
  | "error"

export interface SessionState {
  /** The attempt this is about; a retry is a new one. 0: none. */
  id: number
  phase: VoicePhase
  /** Ended while the microphone was still opening: it closes as soon as it
   *  is open, since it cannot before. */
  finishWanted: boolean
  /** A send waits for the text. */
  sendPending: boolean
  partial: VoicePartial | null
  problem: VoiceProblem | null
  canRetry: boolean
  startedAt: number | null
}

export const IDLE_SESSION: SessionState = {
  id: 0,
  phase: "idle",
  finishWanted: false,
  sendPending: false,
  partial: null,
  problem: null,
  canRetry: false,
  startedAt: null,
}

export type SessionEvent =
  | { type: "start"; id: number }
  /** Audio comes in. */
  | { type: "recording"; id: number; at: number }
  | { type: "partial"; id: number; partial: VoicePartial }
  | { type: "finish"; id: number }
  | { type: "send"; id: number }
  /** The send does not wait any more. */
  | { type: "unsend"; id: number }
  | { type: "polish"; id: number }
  | { type: "fail"; id: number; problem: VoiceProblem; canRetry: boolean }
  /** `next`: the new attempt's number. */
  | { type: "retry"; id: number; next: number }
  /** Done or thrown away. */
  | { type: "end"; id: number }

/** Whether a new dictation may begin. Not over an error that still holds the
 *  audio: that is the person's to retry or discard. */
export function canStart(state: SessionState): boolean {
  return state.phase === "idle" || (state.phase === "error" && !state.canRetry)
}

/** Between the press and the text. */
export function isUnderWay(phase: VoicePhase): boolean {
  return phase !== "idle" && phase !== "error"
}

export function reduceSession(
  state: SessionState,
  event: SessionEvent
): SessionState {
  if (event.type === "start") {
    return canStart(state)
      ? { ...IDLE_SESSION, id: event.id, phase: "starting" }
      : state
  }
  if (event.id !== state.id) return state
  const { phase } = state
  switch (event.type) {
    case "recording":
      if (phase !== "starting") return state
      return {
        ...state,
        phase: state.finishWanted ? "transcribing" : "recording",
        finishWanted: false,
        startedAt: event.at,
      }
    case "partial":
      return phase === "recording"
        ? { ...state, partial: event.partial }
        : state
    case "finish":
      if (phase === "starting") return { ...state, finishWanted: true }
      return phase === "recording"
        ? { ...state, phase: "transcribing", partial: null }
        : state
    case "send":
      return isUnderWay(phase) ? { ...state, sendPending: true } : state
    case "unsend":
      return state.sendPending ? { ...state, sendPending: false } : state
    case "polish":
      return phase === "transcribing" ? { ...state, phase: "polishing" } : state
    case "fail":
      if (!isUnderWay(phase)) return state
      return {
        ...IDLE_SESSION,
        id: state.id,
        phase: "error",
        problem: event.problem,
        canRetry: event.canRetry,
        startedAt: state.startedAt,
      }
    case "retry":
      if (phase !== "error" || !state.canRetry) return state
      return {
        ...IDLE_SESSION,
        id: event.next,
        phase: "transcribing",
        startedAt: state.startedAt,
      }
    case "end":
      return IDLE_SESSION
  }
}

/** What Esc and ✕ do. */
export function discardAction(
  phase: VoicePhase
): "nothing" | "throwAway" | "skipPolish" {
  if (phase === "idle") return "nothing"
  return phase === "polishing" ? "skipPolish" : "throwAway"
}

/** How a dictation came out, for the send that waited for it. */
export interface DictationOutcome {
  text: string
  /** Words may be missing: the microphone was away for a part of it, or the
   *  recognizer gave up on one. */
  incomplete: boolean
  /** All of it is in the editor. */
  inserted: boolean
  /** The person went to another composer meanwhile. */
  left: boolean
}

/** Whether a waiting send may go: only what the person would have sent
 *  having seen it. */
export function maySend(outcome: DictationOutcome): boolean {
  return (
    outcome.text.trim() !== "" &&
    !outcome.incomplete &&
    outcome.inserted &&
    !outcome.left
  )
}
