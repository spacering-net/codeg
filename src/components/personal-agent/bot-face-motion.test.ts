import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  __activeFacesForTests,
  __resetFaceMotionForTests,
  startFaceMotion,
} from "./bot-face-motion"

/**
 * A look that moves forever (thinking, working) must not keep a window
 * repainting for hours: alone, the face eases into the look and leaves the
 * loop. The pointer over it brings the motion back. These drive the real
 * frame loop with a fake clock.
 */

let queue: FrameRequestCallback[] = []
let now = 0

function installFrameClock() {
  queue = []
  now = 0
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    queue.push(cb)
    return queue.length
  })
  vi.stubGlobal("cancelAnimationFrame", () => {})
}

/** Runs every frame asked for, from the last one until `untilMs`. */
function runUntil(untilMs: number, step = 16) {
  while (now <= untilMs) {
    const due = queue
    queue = []
    for (const cb of due) cb(now)
    now += step
  }
}

function face() {
  const el = document.createElement("div")
  document.body.append(el)
  return startFaceMotion(el, "face-under-test")
}

beforeEach(() => {
  installFrameClock()
  __resetFaceMotionForTests()
})

afterEach(() => {
  __resetFaceMotionForTests()
  vi.unstubAllGlobals()
  document.body.innerHTML = ""
})

describe("a face left alone", () => {
  it("rests a working look once it has eased into it", () => {
    const motion = face()
    motion.set({ shape: "ring", small: true, look: "working", glance: null })
    expect(__activeFacesForTests()).toBe(1)

    // Past the window in which it shows the new look.
    runUntil(1600)
    expect(__activeFacesForTests()).toBe(0)
  })

  it("rests a thinking look too", () => {
    const motion = face()
    motion.set({ shape: "ring", small: true, look: "thinking", glance: null })
    runUntil(1600)
    expect(__activeFacesForTests()).toBe(0)
  })

  it("starts moving again when the pointer comes onto it", () => {
    const motion = face()
    motion.set({ shape: "ring", small: true, look: "working", glance: null })
    runUntil(1600)
    expect(__activeFacesForTests()).toBe(0)

    motion.aim([2, 2])
    expect(__activeFacesForTests()).toBe(1)
    // The pointer keeps it in the loop: a face being looked at moves.
    runUntil(3200)
    expect(__activeFacesForTests()).toBe(1)
  })

  it("rests again once the pointer leaves", () => {
    const motion = face()
    motion.set({ shape: "ring", small: true, look: "working", glance: null })
    motion.aim([2, 2])
    runUntil(1000)
    expect(__activeFacesForTests()).toBe(1)

    motion.aim(null)
    runUntil(2600)
    expect(__activeFacesForTests()).toBe(0)
  })
})
