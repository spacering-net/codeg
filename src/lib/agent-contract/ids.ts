/** Transparent string ids (the Rust `string_id!` types). */
export type ItemId = string
export type TurnId = string
export type RequestId = string
/** Which credential a session runs on, for limits and usage reads. */
export type CredentialBinding = string

/** An RFC 3339 UTC time, ending in `Z`. */
export type Timestamp = string
