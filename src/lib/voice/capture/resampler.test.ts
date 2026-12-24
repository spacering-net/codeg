import { describe, expect, it } from "vitest"

import { Resampler, toPcm16 } from "./resampler"

function tone(rate: number, hz: number, seconds: number, amplitude = 0.5) {
  const samples = new Float32Array(Math.round(rate * seconds))
  for (let i = 0; i < samples.length; i++) {
    samples[i] = amplitude * Math.sin((2 * Math.PI * hz * i) / rate)
  }
  return samples
}

/** Everything the resampler makes of `input`, fed in blocks of these sizes
 *  in turn. */
function resample(rate: number, input: Float32Array, sizes: number[]) {
  const resampler = new Resampler(rate, 16_000)
  const output: number[] = []
  let from = 0
  for (let i = 0; from < input.length; i++) {
    const size = sizes[i % sizes.length]
    output.push(...resampler.process(input.slice(from, from + size)))
    from += size
  }
  output.push(...resampler.flush())
  return output
}

describe("Resampler", () => {
  it.each([8_000, 16_000, 44_100, 48_000, 96_000])(
    "keeps the length and the sound of a tone at %i Hz",
    (rate) => {
      const output = resample(rate, tone(rate, 1000, 0.5), [rate / 10])
      expect(Math.abs(output.length - 8000)).toBeLessThanOrEqual(1)
      const expected = tone(16_000, 1000, 0.5)
      for (let i = 200; i < 7800; i++) {
        expect(Math.abs(output[i] - expected[i])).toBeLessThan(0.01)
      }
    }
  )

  it.each([8_000, 44_100, 48_000])(
    "leaves no seams between blocks at %i Hz",
    (rate) => {
      const input = tone(rate, 700, 0.3)
      const whole = resample(rate, input, [input.length])
      const pieces = resample(rate, input, [128, 1, 977, 64])
      expect(pieces).toHaveLength(whole.length)
      for (let i = 0; i < whole.length; i++) {
        expect(Math.abs(pieces[i] - whole[i])).toBeLessThan(1e-4)
      }
    }
  )

  it("removes what 16 kHz cannot hold instead of folding it back", () => {
    const output = resample(48_000, tone(48_000, 10_000, 0.5), [4800])
    const loudest = Math.max(...output.slice(200, 7800).map(Math.abs))
    expect(loudest).toBeLessThan(0.001)
  })
})

describe("toPcm16", () => {
  it("cuts off what is past full scale", () => {
    expect([...toPcm16(new Float32Array([0, 1, -1, 1.7, -2, 0.5]))]).toEqual([
      0, 32767, -32768, 32767, -32768, 16384,
    ])
  })
})
