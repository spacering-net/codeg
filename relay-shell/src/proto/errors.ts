/**
 * Every failure in the protocol library surfaces as a `ProtoError` with a
 * stable machine-readable `code`, so callers can branch (and map to UI copy
 * or close codes) without parsing messages.
 */
export type ProtoErrorCode =
  | "bad_encoding"
  | "bad_origin"
  | "bad_frame"
  | "bad_json"
  | "bad_message"
  | "bad_link"
  | "bad_key"
  | "too_large"
  | "decrypt_failed"
  | "handshake_state"
  | "nonce_exhausted"

export class ProtoError extends Error {
  readonly code: ProtoErrorCode

  constructor(code: ProtoErrorCode, message?: string) {
    super(message ? `${code}: ${message}` : code)
    this.name = "ProtoError"
    this.code = code
  }
}
