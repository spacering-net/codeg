/**
 * One clock for everything a theme moves by itself: at most 30 frames a
 * second, and all of it in the same frame. Two clocks of their own would
 * have the window composed twice as often.
 */

const FRAME_MS = 1000 / 30

const runs = new Set<(now: number) => void>()
let frame = 0
let last = 0

function tick(now: number) {
  frame = requestAnimationFrame(tick)
  if (now - last < FRAME_MS - 2) return
  last = now
  for (const run of [...runs]) run(now)
}

/** `run`, with whatever it throws handed to `failed`: what a theme paints may
 *  not break the window, and a frame or a listener has nobody to catch it. */
export function guarded<Args extends unknown[]>(
  run: (...args: Args) => void,
  failed: (error: unknown) => void
): (...args: Args) => void {
  return (...args) => {
    try {
      run(...args)
    } catch (error) {
      failed(error)
    }
  }
}

/** Calls `run` for every frame until the answer is called. */
export function onTick(run: (now: number) => void): () => void {
  // Each call is one of its own, even of the same function.
  const mine = (now: number) => run(now)
  runs.add(mine)
  if (runs.size === 1) {
    last = performance.now()
    frame = requestAnimationFrame(tick)
  }
  return () => {
    if (runs.delete(mine) && runs.size === 0) cancelAnimationFrame(frame)
  }
}
