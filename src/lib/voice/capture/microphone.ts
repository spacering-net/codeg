// The chosen microphone for the length of a recording: one stream of audio,
// also when the device goes away and another takes over. Recovering follows
// orca's `microphone-recovery.ts` (MIT, Copyright (c) 2026 Lovecast Inc.).

import { openChosenMicrophone, openStream, stopStream } from "./devices"
import { endedEarly } from "./errors"
import { openGraph, type AudioBlock, type MicGraph } from "./graph"
import type { InterruptReason } from "./index"

/** The end of the last word is still on its way when a person stops. */
const TAIL_MS = 250
/** A track goes mute for a moment when the device renegotiates. */
const MUTE_GRACE_MS = 1000
const RECOVERY_MS = 2000
/** How long the chosen microphone has before the default is tried too. */
const CHOSEN_FIRST_MS = 750
/** Resuming is all it takes after most suspensions. */
const RESUME_FIRST_MS = 300
const RETRY_MS = 200

export interface MicrophoneHandlers {
  onBlock(block: AudioBlock): void
  /** It is away; it may come back. */
  onInterrupted(): void
  /** It does not come back. */
  onLost(reason: InterruptReason): void
}

export interface LiveMicrophone {
  label: string
  fellBack: boolean
  /** Takes the last bit of audio. Then end it with the signal. */
  finish(): Promise<void>
}

/** Calls `onTrouble` when `graph` stops giving audio. */
function watch(
  graph: MicGraph,
  onTrouble: (reason: InterruptReason) => void
): () => void {
  const { track, context } = graph
  const devices = navigator.mediaDevices
  let muteTimer: ReturnType<typeof setTimeout> | undefined
  const onEnded = () => onTrouble("device_lost")
  const onMute = () => {
    muteTimer ??= setTimeout(() => onTrouble("muted"), MUTE_GRACE_MS)
  }
  const onUnmute = () => {
    clearTimeout(muteTimer)
    muteTimer = undefined
  }
  const onState = () => {
    // Also Safari's "interrupted" (a call, Siri).
    if (context.state !== "running") onTrouble("suspended")
  }
  // Not every browser ends the track of an unplugged device by event.
  const onDevices = () => {
    if (track.readyState !== "live") onEnded()
  }
  track.addEventListener("ended", onEnded)
  track.addEventListener("mute", onMute)
  track.addEventListener("unmute", onUnmute)
  context.addEventListener("statechange", onState)
  devices.addEventListener("devicechange", onDevices)
  if (track.muted) onMute()
  return () => {
    clearTimeout(muteTimer)
    track.removeEventListener("ended", onEnded)
    track.removeEventListener("mute", onMute)
    track.removeEventListener("unmute", onUnmute)
    context.removeEventListener("statechange", onState)
    devices.removeEventListener("devicechange", onDevices)
  }
}

/** Opens it, until `signal`, which closes it whatever it is doing. */
export async function openMicrophone(
  handlers: MicrophoneHandlers,
  signal: AbortSignal
): Promise<LiveMicrophone> {
  const { stream, deviceId, label, fellBack } =
    await openChosenMicrophone(signal)
  let graph = await openGraph(stream, signal)
  if (signal.aborted) {
    graph.close()
    throw endedEarly()
  }

  /** While it is away: ends the search for a replacement. */
  let recovery: AbortController | null = null
  let lost = false
  let unwatch = () => {}
  let endTail = () => {}

  const adopt = (next: MicGraph) => {
    graph = next
    unwatch = watch(next, onTrouble)
    // No event tells of a state it was already in.
    if (next.track.readyState !== "live") onTrouble("device_lost")
    else if (next.context.state !== "running") onTrouble("suspended")
  }

  const onTrouble = (reason: InterruptReason) => {
    if (signal.aborted || recovery || lost) return
    unwatch()
    handlers.onInterrupted()
    recover(reason)
    endTail()
  }

  const accept = (from: MicGraph) =>
    from.listen((block) => {
      if (from === graph && !recovery && !lost && !signal.aborted) {
        handlers.onBlock(block)
      }
    })

  const recover = (reason: InterruptReason) => {
    const round = new AbortController()
    const old = graph
    recovery = round

    const settle = (next: MicGraph | null) => {
      if (round.signal.aborted) {
        if (next !== old) next?.close()
        return
      }
      recovery = null
      round.abort()
      if (next !== old) old.close()
      if (!next) {
        lost = true
        handlers.onLost(reason)
        return
      }
      adopt(next)
      if (next !== old) accept(next)
    }

    const tryOld = () => {
      if (old.healthy()) settle(old)
      else if (old.track.readyState === "live") {
        void old.context.resume().then(
          () => {
            if (old.healthy()) settle(old)
          },
          () => {}
        )
      }
    }

    const tryDevice = async (id: string | null): Promise<boolean> => {
      try {
        const replacement = await openStream(id)
        if (round.signal.aborted) {
          stopStream(replacement)
          return false
        }
        const next = await openGraph(replacement, round.signal)
        if (!next.healthy()) {
          next.close()
          return false
        }
        settle(next)
        return true
      } catch {
        // Its route may still be opening.
        return false
      }
    }

    let defaultTried = false
    const tryDefault = async () => {
      if (defaultTried || round.signal.aborted) return
      defaultTried = true
      while (!round.signal.aborted && !(await tryDevice(null))) {
        await new Promise((resolve) => setTimeout(resolve, RETRY_MS))
      }
    }

    const tryChosen = async (id: string) => {
      if (!(await tryDevice(id))) await tryDefault()
    }

    const first = reason === "suspended" ? RESUME_FIRST_MS : 0
    const timers = [
      setTimeout(() => settle(null), RECOVERY_MS),
      setTimeout(
        () => void (deviceId ? tryChosen(deviceId) : tryDefault()),
        first
      ),
      // A request for a microphone cannot be taken back, so one that hangs
      // must not use up the default's time.
      setTimeout(() => void tryDefault(), first + CHOSEN_FIRST_MS),
    ]
    const poll = setInterval(tryOld, RETRY_MS)
    round.signal.addEventListener("abort", () => {
      for (const timer of timers) clearTimeout(timer)
      clearInterval(poll)
    })
    tryOld()
  }

  signal.addEventListener("abort", () => {
    unwatch()
    recovery?.abort()
    graph.close()
    endTail()
  })
  adopt(graph)
  accept(graph)

  return {
    label,
    fellBack,
    async finish() {
      const gone = () => signal.aborted || recovery !== null || lost
      if (gone()) return
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, TAIL_MS)
        endTail = () => {
          clearTimeout(timer)
          resolve()
        }
      })
      if (!gone()) await graph.drain()
    },
  }
}
