import { isRecord, oneOf } from "./guards"
import { APPROVAL_SUBJECTS, type ApprovalSubject } from "./request"

/** A saved native trust entry, as an agent's settings page lists it. */
export interface TrustRecord {
  /** The folder (or file) the entry is for. */
  path: string
  /** What was trusted: `workspace_trust`, `hooks`, `mcp_servers`, … */
  subject: ApprovalSubject
  /** The native value as stored (`trusted`, a hook hash, …). */
  value: string
  /** The entry inside the subject (a server or hook name). */
  detail?: string
}

export function parseTrustRecord(value: unknown): TrustRecord | null {
  if (!isRecord(value) || typeof value.path !== "string") return null
  const record = value as unknown as TrustRecord
  return {
    ...record,
    subject: oneOf(record.subject, APPROVAL_SUBJECTS, "unknown"),
  }
}
