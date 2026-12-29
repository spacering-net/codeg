"use client"

// Event family: lifecycle and errors (turn failures, load).

import type { NotifyAction } from "@/lib/notify"

/**
 * A session id we are willing to interpolate into a shell command we hand the
 * user to run (`codex unarchive <id>`). Anchored and UUID-shaped on purpose:
 * the whole string must be an id, so no whitespace or shell metacharacter can
 * ride along and turn one command into two. Codex rollout ids are UUIDs.
 */
export const SESSION_UUID =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

/**
 * One account of a failed turn (see `notifyTurnFailure`): an AIR terminal
 * record — the adapter's own wording and recovery buttons — or codeg's
 * `turn_failed_*` verdict, which may carry the agent's stderr tail.
 */
export type TurnFailurePart =
  | {
      kind: "typed"
      recordId: string
      title: string
      description?: string
      actions: NotifyAction[]
    }
  | {
      kind: "verdict"
      title: string
      /** The agent's own account behind the verdict, as the second line. */
      description?: string
      evidence?: string
      /** Buttons of the verdict's own, for a failure no typed record explains. */
      actions?: NotifyAction[]
    }

/** What a connection's current turn has told about its failures. */
export interface TurnFailureState {
  /** Every notification this turn raised — what the next prompt retires. */
  keys: Set<string>
  /** AIR terminal record id → its notification's key. */
  typedKeys: Map<string, string>
  /** The latest typed account — the one a later verdict belongs with. */
  lastTyped?: {
    key: string
    title: string
    description?: string
    actions: NotifyAction[]
  }
  /** codeg's verdict; `paired` once a typed account carries it. */
  verdict?: { key: string; evidence?: string; paired: boolean }
}
