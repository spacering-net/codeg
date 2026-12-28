import type { CallOptions, UnsubscribeFn } from "./types"

// Between one ask and the next, while the network does not answer. Nobody
// watches a hidden page, and it asks at once when it is shown.
const PAUSE_INITIAL_MS = 1_000
const PAUSE_MAX_MS = 8_000
const PAUSE_HIDDEN_MAX_MS = 32_000
// An ask that got no answer in time is given twice as long the next time, up
// to this: the way may be slow rather than gone.
const LONGEST_WAIT_MS = 60_000

/** What asking again has to know of the transport that asks. */
export interface AskedLink {
  /** Fires when the link is there again after it was gone. */
  onReconnect(callback: () => void): UnsubscribeFn
  /** Whether a call failed only because no answer came: nobody knows what
   *  became of it. */
  isUnanswered(error: unknown): boolean
  /** Nobody uses the transport any more. */
  isClosed(): boolean
}

function reasonOf(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException("Aborted", "AbortError")
}

/**
 * Asks until the server answers, whatever it answers: `ask` is made again
 * while it only fails to get through, for as long as that is what is broken.
 * Only for what may be asked twice (`CallOptions.untilAnswered`).
 *
 * The next ask waits a little longer each time, and goes out at once when
 * there is a sign of the network. The link coming back also gives up an ask
 * made before it was gone: its request went with the old network and would
 * only run into its limit.
 *
 * `options.signal` stops it. An ask already out is not cut short where the
 * transport can't cancel it: its answer may still say what was started.
 * `options.repeatUntil` ends the repeating, by the clock: the timers of a page
 * stand still while the device sleeps.
 */
export async function askUntilAnswered<T>(
  ask: (options: CallOptions) => Promise<T>,
  link: AskedLink,
  options: CallOptions & { timeoutMs: number }
): Promise<T> {
  const { signal, timeoutMs, repeatUntil = Infinity } = options
  let failed = 0
  for (;;) {
    let lost: unknown
    if (signal?.aborted) throw reasonOf(signal)
    const cancel = new AbortController()
    const onStop = () => cancel.abort()
    signal?.addEventListener("abort", onStop, { once: true })
    let linkIsBack = false
    let off: UnsubscribeFn = () => {}
    const superseded = new Promise<never>((_, reject) => {
      off = link.onReconnect(() => {
        linkIsBack = true
        cancel.abort()
        reject(new DOMException("The link is back", "AbortError"))
      })
    })
    try {
      return await Promise.race([
        ask({
          ...options,
          untilAnswered: false,
          signal: cancel.signal,
          timeoutMs: Math.min(
            timeoutMs * 2 ** failed,
            Math.max(timeoutMs, LONGEST_WAIT_MS)
          ),
        }),
        superseded,
      ])
    } catch (error) {
      if (signal?.aborted) throw reasonOf(signal)
      if (link.isClosed()) throw error
      if (!linkIsBack && !link.isUnanswered(error)) throw error
      lost = error
    } finally {
      off()
      signal?.removeEventListener("abort", onStop)
    }
    const sign = linkIsBack || (await pause(failed, link, signal))
    if (Date.now() >= repeatUntil) throw lost
    failed = sign ? 0 : failed + 1
  }
}

/** Waits before the next ask. True when something says the network is there
 *  (the link is back, the browser is online, the page is shown again). */
function pause(
  failed: number,
  link: AskedLink,
  signal: AbortSignal | undefined
): Promise<boolean> {
  const longest =
    document.visibilityState === "hidden" ? PAUSE_HIDDEN_MAX_MS : PAUSE_MAX_MS
  const ms = Math.min(PAUSE_INITIAL_MS * 2 ** failed, longest)
  return new Promise((resolve) => {
    const end = (sign: boolean) => {
      clearTimeout(timer)
      off()
      window.removeEventListener("online", onSign)
      document.removeEventListener("visibilitychange", onShown)
      signal?.removeEventListener("abort", onStop)
      resolve(sign)
    }
    const onSign = () => end(true)
    const onStop = () => end(false)
    const onShown = () => {
      if (document.visibilityState === "visible") end(true)
    }
    const timer = setTimeout(() => end(false), ms)
    const off = link.onReconnect(onSign)
    window.addEventListener("online", onSign)
    document.addEventListener("visibilitychange", onShown)
    signal?.addEventListener("abort", onStop, { once: true })
  })
}
