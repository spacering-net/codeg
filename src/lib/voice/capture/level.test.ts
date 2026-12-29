import { describe, expect, it } from "vitest"

import { SoundMeter, loudness, rmsOf } from "./level"

describe("loudness", () => {
  it("goes from a quiet room to a loud voice in even steps of decibels", () => {
    expect(loudness(0)).toBe(0)
    expect(loudness(0.001)).toBe(0)
    expect(loudness(0.0224)).toBeCloseTo(0.5, 1)
    expect(loudness(0.5)).toBe(1)
  })

  it("measures a block", () => {
    expect(rmsOf(new Float32Array([0.5, -0.5, 0.5, -0.5]))).toBeCloseTo(0.5)
    expect(rmsOf(new Float32Array(0))).toBe(0)
  })
})

describe("SoundMeter", () => {
  it("takes a click for silence and a short word for sound", () => {
    const click = new SoundMeter()
    for (const rms of [0.0005, 0.2, 0.0005]) click.add(rms)
    expect(click.silent).toBe(true)
    const word = new SoundMeter()
    for (const rms of [0.0005, 0.02, 0.03, 0.0005]) word.add(rms)
    expect(word.silent).toBe(false)
  })

  it("gets used to a steady noise, and still hears a voice over it", () => {
    const meter = new SoundMeter()
    let voice = true
    for (let i = 0; i < 300; i++) voice = meter.add(0.02)
    expect(voice).toBe(false)
    expect(meter.add(0.1)).toBe(true)
  })

  it("does not take long talk for noise", () => {
    const meter = new SoundMeter()
    let last = 0
    for (let i = 0; i < 1200; i++) {
      // Words with a short pause after each.
      if (meter.add(i % 6 === 5 ? 0.004 : 0.06)) last = i
    }
    expect(last).toBe(1198)
  })
})
