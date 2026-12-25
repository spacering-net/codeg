import type { AgentType } from "@/lib/types"

import type { Timestamp } from "./ids"

/**
 * An agent instance id: `"<kind>"` for the kind's default instance (so every
 * stored `agent_type` is already one) and `"<kind>@<slug>"` for an added one.
 * `<kind>` is the `AgentType` wire form, which never contains `@`.
 */
export type AgentInstanceId = string

/** The longest instance slug. */
export const MAX_INSTANCE_SLUG_LEN = 40

/** Lowercase ASCII letters, digits and `-`, not starting with `-`. */
export function isValidInstanceSlug(slug: string): boolean {
  return (
    slug.length > 0 &&
    slug.length <= MAX_INSTANCE_SLUG_LEN &&
    !slug.startsWith("-") &&
    /^[a-z0-9-]+$/.test(slug)
  )
}

export interface ParsedInstanceId {
  kind: AgentType
  /** `null` for the kind's default instance. */
  slug: string | null
}

/**
 * Splits an id at its first `@`; `null` for an empty kind or an invalid slug.
 * Unlike the Rust side it can't tell whether the kind exists.
 */
export function parseAgentInstanceId(id: string): ParsedInstanceId | null {
  const at = id.indexOf("@")
  if (at === -1) return id ? { kind: id, slug: null } : null
  const kind = id.slice(0, at)
  const slug = id.slice(at + 1)
  return kind && isValidInstanceSlug(slug) ? { kind, slug } : null
}

export function formatAgentInstanceId(
  kind: AgentType,
  slug?: string | null
): AgentInstanceId {
  return slug ? `${kind}@${slug}` : kind
}

/** An instance as lists and pickers show it. */
export interface InstanceSummary {
  id: AgentInstanceId
  name: string
  color?: string
  enabled?: boolean
  /** "Use as a backup account" for usage-limit switching. */
  use_as_backup?: boolean
  /** How an added instance keeps its account; absent for the default one. */
  account_mode?: AccountMode
  /** Set once deleted: the row stays as a tombstone. */
  removed_at?: Timestamp
}

export type AccountMode = "separate_folder" | "share_history" | "preset"
