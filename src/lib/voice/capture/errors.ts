import type { MicProblem } from "../types"

export class MicError extends Error {
  constructor(
    readonly problem: MicProblem,
    message?: string
  ) {
    super(message ?? problem)
    this.name = "MicError"
  }
}

/** What a recording ended before it began rejects with. The one who ended it
 *  has nothing to show for it. */
export const endedEarly = () =>
  new MicError("mic_busy", "The recording was ended before it began")

function nameOf(error: unknown): string {
  return typeof error === "object" && error !== null && "name" in error
    ? String(error.name)
    : ""
}

/** The microphone asked for by its id is not there. An unplugged one is
 *  either, by browser. */
export function isMissingDevice(error: unknown): boolean {
  const name = nameOf(error)
  return name === "OverconstrainedError" || name === "NotFoundError"
}

/** What `getUserMedia` and the audio graph throw, as a {@link MicError}. */
export function toMicError(error: unknown): MicError {
  if (error instanceof MicError) return error
  const message = error instanceof Error ? error.message : String(error)
  switch (nameOf(error)) {
    case "NotAllowedError":
    case "SecurityError":
      return new MicError("mic_denied", message)
    case "NotFoundError":
    case "OverconstrainedError":
      return new MicError("mic_missing", message)
    case "NotSupportedError":
    case "TypeError":
      return new MicError("mic_unsupported", message)
    default:
      // NotReadableError, AbortError, InvalidStateError.
      return new MicError("mic_busy", message)
  }
}
