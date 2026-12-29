/** The marks, embeddings, overrides and isolates of Unicode's bidirectional
 *  algorithm (UAX #9), with the characters that end them. */
const DIRECTION_CONTROLS = /[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g

/**
 * `text` with its direction controls written out (`\u202e`), for what someone
 * is asked to approve. They have no shape of their own, and with one in it a
 * file name or a command is drawn in another order than it is used in. Text
 * that runs right to left by its letters stays as it is.
 */
export function showDirectionControls(text: string): string {
  return text.replace(
    DIRECTION_CONTROLS,
    (control) => `\\u${control.charCodeAt(0).toString(16).padStart(4, "0")}`
  )
}
