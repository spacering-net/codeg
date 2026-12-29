/**
 * What a failed send says about its message. Two failures don't mean "not
 * sent": the answer got lost on the way, or the backend itself can't tell. As
 * with `turn-busy.ts`, the backend's own word is recognized by its Display
 * string, which is all a Tauri rejection carries.
 */

import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"

/** Whether `error` carries the backend's `words`. */
function says(error: unknown, words: string): boolean {
  const appError = extractAppCommandError(error)
  const texts = appError
    ? [appError.message, appError.detail]
    : [toErrorMessage(error)]
  return texts.some((text) => text?.includes(words))
}

/** The backend's Display string of an error for this very case. */
const DELIVERY_UNKNOWN_MARKER =
  "it isn't known whether this message reached the agent"

/** The message went out before under the same id, and Codeg went away before
 *  the agent confirmed it. It is never sent under that id again. */
export class DeliveryUnknownError extends Error {
  constructor() {
    super(DELIVERY_UNKNOWN_MARKER)
    this.name = "DeliveryUnknownError"
  }
}

/** The `DeliveryUnknownError` `error` stands for, or null when it is some
 *  other failure. */
export function asDeliveryUnknownError(
  error: unknown
): DeliveryUnknownError | null {
  if (error instanceof DeliveryUnknownError) return error
  return says(error, DELIVERY_UNKNOWN_MARKER)
    ? new DeliveryUnknownError()
    : null
}

/** Codeg failed in the middle of sending, and can't say how far it got. */
const SENDING_STOPPED_MARKER = "sending the message stopped"

/** Whether a call that went out failed without telling what became of it. */
export function isAnswerLost(error: unknown): boolean {
  const appError = extractAppCommandError(error)
  if (appError?.code === "network_error") {
    // Also what an error reply without a body of its own reads as (a proxy's
    // 413): the server turned the request down.
    return !/^(?:Remote returned )?HTTP 4\d\d\b/.test(appError.message)
  }
  if (says(error, SENDING_STOPPED_MARKER)) return true
  // `fetch` rejects with these when it got no answer.
  if (error instanceof TypeError) return true
  // Not every DOMException is an Error.
  const name = (error as { name?: unknown } | null)?.name
  return name === "AbortError" || name === "TimeoutError"
}
