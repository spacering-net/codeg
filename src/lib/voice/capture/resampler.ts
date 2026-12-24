// The microphone's own rate to 16 kHz. `Resampler` is orca's
// `streaming-sinc-resampler.ts` (MIT, Copyright (c) 2026 Lovecast Inc.) with
// `flush` added.

/** Zero crossings of the kernel on each side; with a Blackman window 16 keep
 *  what folds back below about -70 dB. */
const ZERO_CROSSINGS = 16
const STEPS_PER_CROSSING = 256
/** The cutoff as a share of the lower rate's half, which leaves the filter
 *  room to fall off. */
const ROLLOFF = 0.9

function buildKernel(): Float32Array {
  const length = ZERO_CROSSINGS * STEPS_PER_CROSSING
  // The interpolation reads one past the last step.
  const kernel = new Float32Array(length + 2)
  kernel[0] = 1
  for (let i = 1; i <= length; i++) {
    const x = i / STEPS_PER_CROSSING
    const r = i / length
    const blackman =
      0.42 + 0.5 * Math.cos(Math.PI * r) + 0.08 * Math.cos(2 * Math.PI * r)
    kernel[i] = (Math.sin(Math.PI * x) / (Math.PI * x)) * blackman
  }
  return kernel
}

let kernel: Float32Array | null = null

/** A windowed-sinc resampler, up or down, for a stream that comes in blocks
 *  of any size: the blocks leave no seams. */
export class Resampler {
  private readonly kernel: Float32Array
  private readonly passthrough: boolean
  private readonly step: number
  private readonly scale: number
  private readonly halfWidth: number
  private history: Float32Array
  private historyLength: number
  /** Where in `history` the next output sample lies. */
  private position: number

  constructor(inputRate: number, outputRate: number) {
    this.kernel = kernel ??= buildKernel()
    this.passthrough = inputRate === outputRate
    this.step = inputRate / outputRate
    this.scale = Math.min(1, outputRate / inputRate) * ROLLOFF
    this.halfWidth = ZERO_CROSSINGS / this.scale
    // Zeros ahead put the first output on the first input sample.
    this.historyLength = Math.ceil(this.halfWidth)
    this.position = this.historyLength
    this.history = new Float32Array(this.historyLength * 2 + 256)
  }

  process(input: Float32Array): Float32Array {
    if (this.passthrough) return input
    this.append(input)
    const { history, kernel, halfWidth } = this
    const lastIndex = this.historyLength - 1
    const kernelScale = this.scale * STEPS_PER_CROSSING
    const output = new Float32Array(
      Math.ceil(this.historyLength / this.step) + 1
    )
    let count = 0
    while (this.position + halfWidth <= lastIndex) {
      const center = this.position
      const first = Math.ceil(center - halfWidth)
      const last = Math.floor(center + halfWidth)
      let sum = 0
      for (let i = first; i <= last; i++) {
        const at = Math.abs(center - i) * kernelScale
        const index = Math.floor(at)
        const low = kernel[index]
        sum += history[i] * (low + (at - index) * (kernel[index + 1] - low))
      }
      output[count++] = sum * this.scale
      this.position += this.step
    }
    this.dropUsed()
    return output.subarray(0, count)
  }

  /** What the filter still holds back at the end of the stream. */
  flush(): Float32Array {
    return this.passthrough
      ? new Float32Array(0)
      : this.process(new Float32Array(Math.ceil(this.halfWidth)))
  }

  private append(input: Float32Array): void {
    const needed = this.historyLength + input.length
    if (needed > this.history.length) {
      const grown = new Float32Array(needed * 2)
      grown.set(this.history.subarray(0, this.historyLength))
      this.history = grown
    }
    this.history.set(input, this.historyLength)
    this.historyLength = needed
  }

  private dropUsed(): void {
    const used = Math.floor(this.position - this.halfWidth)
    if (used <= 0) return
    this.history.copyWithin(0, used, this.historyLength)
    this.historyLength -= used
    this.position -= used
  }
}

/** 16-bit samples. Browsers hand out samples past ±1, and so does the
 *  filter; those are cut off rather than wrapped around. */
export function toPcm16(samples: Float32Array): Int16Array {
  const pcm = new Int16Array(samples.length)
  for (let i = 0; i < samples.length; i++) {
    const sample = Math.max(-1, Math.min(1, samples[i]))
    pcm[i] = Math.round(sample * (sample < 0 ? 0x8000 : 0x7fff))
  }
  return pcm
}
