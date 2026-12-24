// How loud the microphone is, and whether anything is being said. Works on
// blocks of 100 ms.

export function rmsOf(samples: Float32Array): number {
  if (samples.length === 0) return 0
  let sum = 0
  for (const sample of samples) sum += sample * sample
  return Math.sqrt(sum / samples.length)
}

/** A quiet room (-52 dBFS) is 0, a loud voice (-14 dBFS) is 1; even steps in
 *  between as the ear hears them, in decibels. */
const QUIET_DB = -52
const LOUD_DB = -14

export function loudness(rms: number): number {
  if (rms <= 0) return 0
  const db = 20 * Math.log10(rms)
  return Math.max(0, Math.min(1, (db - QUIET_DB) / (LOUD_DB - QUIET_DB)))
}

/** Below this is no sound at all; also where orca puts its noise floor's
 *  bottom. Low on purpose: a recording wrongly called silent is lost words,
 *  one wrongly recognized is only an empty answer. */
const NEAR_SILENCE = 0.004
/** A key's click is one block; the shortest word is more. */
const HEARD_BLOCKS = 2
/** The quietest voice, in a quiet room. */
const QUIET_VOICE = 0.006
/** How far a voice stands out of the room's noise. */
const VOICE_OVER_NOISE = 2.5

export class SoundMeter {
  private noise = NEAR_SILENCE
  private audibleBlocks = 0

  /** Takes the next block; whether there is a voice in it. */
  add(rms: number): boolean {
    if (rms >= NEAR_SILENCE) this.audibleBlocks++
    const voice = rms > Math.max(QUIET_VOICE, this.noise * VOICE_OVER_NOISE)
    // Falls fast and rises slowly, so that it follows the pauses between
    // words and not the words.
    this.noise += (rms - this.noise) * (rms < this.noise ? 0.3 : 0.01)
    return voice
  }

  /** Nothing so far is worth recognizing. */
  get silent(): boolean {
    return this.audibleBlocks < HEARD_BLOCKS
  }
}
