/**
 * The agent contract's TypeScript mirror (Rust `codeg_protocol::agent`).
 * Field names, tags and omissions follow the Rust serde shapes: snake_case
 * fields, tagged unions on `type`, absent optional fields and empty lists
 * left out, `null` only on the clearable `session.patch` fields. The
 * `parse…` helpers map unknown tags to each open enum's catch-all.
 */
export * from "./capabilities"
export * from "./dispatch"
export * from "./event"
export * from "./failure"
export * from "./ids"
export * from "./instance"
export * from "./item"
export * from "./moves"
export * from "./option"
export * from "./readiness"
export * from "./request"
export * from "./session"
export * from "./snapshot"
export * from "./source"
export * from "./trust"
