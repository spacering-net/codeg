// Calls for `commands::agent_instances` (tasks B1, B4). New calls go here, not
// in `@/lib/api`; contract types come from `@/lib/agent-contract`.
import type {
  AccountMode,
  AgentInstanceId,
  InstanceSummary,
} from "@/lib/agent-contract"
import { getTransport } from "@/lib/transport"

/**
 * Emitted after a kind's accounts were added, edited, reordered, deleted or
 * repaired; payload `{ kind }` (an `AgentType` value).
 */
export const AGENT_INSTANCES_CHANGED_EVENT = "agent-instances-changed"

export interface CreateAgentInstanceInput {
  /** `AgentType` value */
  kind: string
  /** validated by `isValidInstanceSlug` */
  slug: string
  name: string
  color?: string | null
  accountMode: AccountMode
  /** As typed; never resolved. Absent: a directory Codeg makes. */
  homeDir?: string | null
  /** `share_history` / `preset` target; absent: the kind's default account. */
  shareWith?: AgentInstanceId | null
  /** Stored like the kind's own env. */
  env?: Record<string, string>
}

/** An absent field is left as it is; `color: null` clears the colour. */
export interface UpdateAgentInstanceInput {
  name?: string
  color?: string | null
  enabled?: boolean
  useAsBackup?: boolean
  env?: Record<string, string>
}

/**
 * Every account, default ones included: kinds in the agents' order, each
 * kind's accounts in its Accounts (backup) order. Deleted ones only with
 * `includeRemoved`.
 */
export function listAgentInstances(opts?: {
  includeRemoved?: boolean
}): Promise<InstanceSummary[]> {
  return getTransport().call("agent_instances_list", {
    includeRemoved: opts?.includeRemoved ?? false,
  })
}

export function createAgentInstance(
  input: CreateAgentInstanceInput
): Promise<InstanceSummary> {
  return getTransport().call("agent_instances_create", { input })
}

/** A default account takes only `useAsBackup`. */
export function updateAgentInstance(
  id: AgentInstanceId,
  patch: UpdateAgentInstanceInput
): Promise<InstanceSummary> {
  return getTransport().call("agent_instances_update", { id, patch })
}

/**
 * Puts `ids` first, in this order; the kind's accounts left out follow in
 * the order they had.
 */
export function setAgentBackupOrder(
  kind: string,
  ids: AgentInstanceId[]
): Promise<void> {
  return getTransport().call("agent_instances_set_backup_order", { kind, ids })
}

/**
 * Deletes the account: its row is kept as a tombstone, its id never reused.
 * Refused while other accounts share history through it. A Codex shadow
 * home is taken apart; a folder Codeg made goes to the trash once nothing
 * references it.
 */
export function deleteAgentInstance(id: AgentInstanceId): Promise<void> {
  return getTransport().call("agent_instances_delete", { id })
}

/**
 * "Repair shared folder": moves a shadow home's conflicting entries aside
 * (kept) and links the shared ones again.
 */
export function repairAgentInstanceSharing(id: AgentInstanceId): Promise<void> {
  return getTransport().call("agent_instances_repair_sharing", { id })
}

/**
 * The env an account launches with, read on demand (lists leave it out: it
 * may hold keys). A default account's is its agent's; `{}` when none.
 */
export function getAgentInstanceEnv(
  id: AgentInstanceId
): Promise<Record<string, string>> {
  return getTransport().call("agent_instances_get_env", { id })
}

/**
 * The modes an added account of `kind` can take (from the catalog). Codex
 * leaves out `share_history` where shadow homes don't work.
 */
export function getAgentAccountModes(kind: string): Promise<AccountMode[]> {
  return getTransport().call("agent_instances_account_modes", { kind })
}

/** "Switch accounts automatically when a usage limit is reached". */
export function getAutoSwitchOnLimit(): Promise<boolean> {
  return getTransport().call("agent_instances_get_auto_switch")
}

export function setAutoSwitchOnLimit(on: boolean): Promise<void> {
  return getTransport().call("agent_instances_set_auto_switch", { on })
}
