"use client"

import { useEffect, useRef, useState } from "react"

import { TokenCountAccumulator, TokenSpeedTracker } from "@/lib/token-speed"

/**
 * Sample period. One timer does all three jobs the reading needs — take a
 * measurement, repaint, and decay through a silent gap — so the gauge ticks at
 * a steady 2 Hz whether or not the wire is busy. Without a clock of its own the
 * reading would freeze rather than fall through a quiet long-running tool, a
 * retry backoff, or a permission / question prompt blocking the turn.
 *
 * The connection dispatches far more often than this (once per wire envelope),
 * but the smoother is time-constant based rather than per-event, so a coarser
 * regular sample reads the same rate for a fraction of the work.
 */
const SAMPLE_MS = 500
/** Clamp, so a nonsense spike can never stretch the row it renders in. */
const MAX_TPS = 999.9

/** What a running turn's own agent has written so far. */
export interface SpeedSample {
  /** The turn; another one measures from scratch. */
  id: string
  /** Its text and reasoning, one entry per item, in transcript order. */
  texts: readonly string[]
}

/**
 * Live token-output-speed for one streaming turn, in tok/s: a local estimate
 * from what its agent has written. The root agent only — a sub-agent's output
 * belongs to its own card rather than to this turn's rate.
 *
 * `null` means "nothing to show": the turn has produced no output yet, or the
 * reading doesn't cover a meaningful slice of wall clock yet. The caller is
 * expected to mount this for the life of one turn and unmount when it ends.
 *
 * TODO: root-agent only; give sub-agent cards their own reading if cross-agent
 * delegation speed becomes something users ask about.
 */
export function useTokenOutputSpeed(
  sample: SpeedSample,
  paused = false
): number | null {
  const [tps, setTps] = useState<number | null>(null)

  // The sampler below runs off a timer rather than off this component's
  // render, so it reads the sample through a ref. Written in an effect (never
  // during render); being one commit behind costs at most a frame, which the
  // cumulative counts absorb on the next sample anyway.
  const sampleRef = useRef(sample)
  useEffect(() => {
    sampleRef.current = sample
  })

  useEffect(() => {
    if (paused) return
    const counts = new TokenCountAccumulator()
    const tracker = new TokenSpeedTracker()
    let turnId: string | null = null
    /**
     * When we last saw the turn holding no eligible output at all, or `null`
     * when we can't claim that — a mid-turn attach and a hydration both arrive
     * with tokens produced over a window we never watched.
     */
    let emptyAt: number | null = null

    /** Cumulative estimated tokens. Only appended text is scanned. */
    const measure = (): number => {
      const live = sampleRef.current
      // Another turn's texts are swapped in wholesale instead of appended to,
      // so the accumulator's cached per-text prefixes can describe entirely
      // different text — re-seat on an identity change.
      if (live.id !== turnId) {
        turnId = live.id
        counts.reset()
        tracker.reset()
        // Whatever we knew about the old turn says nothing about this one.
        emptyAt = null
      }
      counts.beginPass()
      for (const text of live.texts) counts.push(text)
      return counts.endPass()
    }

    // Seed from whatever has already streamed, so a mid-turn attach (a refresh,
    // a reconnect, a tab reopened while the agent was talking) measures a real
    // rate from here on instead of the whole accumulated turn. Deliberately
    // publishes nothing: `observe` only seeds on its first call, and setting
    // state in an effect body is a lint error besides.
    const initial = measure()
    if (initial > 0) tracker.observe(initial, performance.now())
    else emptyAt = performance.now()

    const timer = setInterval(() => {
      const now = performance.now()
      const total = measure()

      // Nothing produced yet: the turn is still waiting on its first token, or
      // running a tool before it says anything. The tracker must not see this
      // — a turn that thought for three seconds would carry three seconds of
      // zeros into its average and open at a third of the true rate, climbing
      // for seconds afterwards. Note when we saw nothing instead.
      if (total <= 0) {
        tracker.reset()
        emptyAt = now
        return
      }

      if (emptyAt != null) {
        // The turn held nothing one sample ago, so this whole count was
        // produced inside that window: seed at zero there and let the observe
        // below measure it, rather than burning it as a bare baseline.
        tracker.observe(0, emptyAt)
        emptyAt = null
      }

      // `null` is "still seeding / warming up", not "zero" — hold the last
      // reading rather than blinking out.
      const rate = tracker.observe(total, now)
      if (rate == null) return
      setTps(Math.min(Math.max(rate, 0), MAX_TPS))
    }, SAMPLE_MS)

    return () => clearInterval(timer)
  }, [paused])

  return tps
}
