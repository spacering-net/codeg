/*
 * The audio thread's half of voice input (src/lib/voice/capture/graph.ts):
 * hands the microphone's samples to the page, a tenth of a second at a time
 * and at the device's own rate. The page resamples them.
 */
/* global AudioWorkletProcessor, registerProcessor, sampleRate */

class CaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super()
    this.block = new Float32Array(Math.round(sampleRate / 10))
    this.length = 0
    this.port.onmessage = ({ data }) => {
      if (data !== "flush") return
      this.send()
      this.port.postMessage("flushed")
    }
  }

  send() {
    if (this.length === 0) return
    const block =
      this.length === this.block.length
        ? this.block
        : this.block.slice(0, this.length)
    // The transfer takes the samples away from here.
    this.port.postMessage(block, [block.buffer])
    this.block = new Float32Array(Math.round(sampleRate / 10))
    this.length = 0
  }

  process(inputs) {
    const samples = inputs[0]?.[0]
    if (!samples) return true
    let from = 0
    while (from < samples.length) {
      const count = Math.min(
        samples.length - from,
        this.block.length - this.length
      )
      this.block.set(samples.subarray(from, from + count), this.length)
      this.length += count
      from += count
      if (this.length === this.block.length) this.send()
    }
    return true
  }
}

registerProcessor("codeg-voice-capture", CaptureProcessor)
