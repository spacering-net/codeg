/**
 * The skeleton's placeholder for a body another stream writes. Every use is
 * `throw notImplemented("<stream>")` under a `// NOT_IMPLEMENTED(<stream>)`
 * line, so a stream finds its work with a grep and the checkpoint can route a
 * thrown one back to it.
 */

/** Thrown by skeleton code that a later stream implements. */
export class NotImplementedError extends Error {
  /** The stream that owns the missing body, e.g. `"U2"`. */
  readonly stream: string

  constructor(stream: string) {
    super(`not implemented yet (${stream})`)
    this.name = "NotImplementedError"
    this.stream = stream
  }
}

/** The error to throw from a skeleton body owned by `stream`. */
export function notImplemented(stream: string): NotImplementedError {
  return new NotImplementedError(stream)
}

/** Whether `error` is a skeleton placeholder, and whose. */
export function notImplementedStream(error: unknown): string | null {
  return error instanceof NotImplementedError ? error.stream : null
}
