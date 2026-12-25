// What the Accounts section shows, worked out from the instances and their
// readiness: the rows, their order, and the add dialog's rules.

import {
  MAX_INSTANCE_SLUG_LEN,
  formatAgentInstanceId,
  isValidInstanceSlug,
  parseAgentInstanceId,
  parseReadinessSnapshot,
  type AccountMode,
  type AgentInstanceId,
  type InstanceSummary,
  type ReadinessSnapshot,
} from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"

/** The backend's longest account name (`MAX_INSTANCE_NAME_CHARS`). */
export const MAX_ACCOUNT_NAME_CHARS = 64

/** The one line a row says about an account, from its readiness. */
export type AccountStatus =
  | "checking"
  | "signed_in"
  | "signed_out"
  /** Codeg can't tell; never shown as signed out (DESIGN §8). */
  | "sign_in_unknown"
  | "disabled"
  | "needs_repair"
  | "broken"
  /** The agent itself isn't ready (not installed, too old, …). */
  | "unavailable"
  | "unknown"

/** One account as the section lists it. */
export interface AccountListItem {
  id: AgentInstanceId
  instance: InstanceSummary
  /** The kind's own account: named after the agent, never deleted. */
  isDefault: boolean
  name: string
  color: string | null
  enabled: boolean
  useAsBackup: boolean
  /** How an added account keeps its account; `null` for the default one. */
  mode: AccountMode | null
  readiness: ReadinessSnapshot | null
  /** `null` until its readiness is known (an off account is `disabled`). */
  status: AccountStatus | null
  /** Its readiness asks for a sign-in, and it has one (not a preset). */
  offersSignIn: boolean
  /** Its readiness asks for "Repair shared folder", and it shares history. */
  offersRepair: boolean
}

export function instanceKindOf(id: AgentInstanceId): AgentType | null {
  return parseAgentInstanceId(id)?.kind ?? null
}

export function isDefaultInstanceId(id: AgentInstanceId): boolean {
  return !id.includes("@")
}

/** The kind's instances, deleted ones included, in the order given. */
export function instancesOfKind(
  instances: readonly InstanceSummary[],
  kind: AgentType
): InstanceSummary[] {
  return instances.filter((instance) => instanceKindOf(instance.id) === kind)
}

export function isLive(instance: InstanceSummary): boolean {
  return !instance.removed_at
}

export function accountStatus(
  enabled: boolean,
  snapshot: ReadinessSnapshot | null
): AccountStatus | null {
  if (!enabled) return "disabled"
  if (!snapshot) return null
  const launch = snapshot.launch
  if (launch.type === "checking") return "checking"
  if (launch.type === "blocked") {
    switch (launch.reason) {
      case "disabled":
        return "disabled"
      case "needs_sign_in":
        // Blocked on a sign-in Codeg can't confirm is missing (DESIGN §8.2).
        return snapshot.auth === "unknown" ? "sign_in_unknown" : "signed_out"
      case "broken":
        return snapshot.fix === "repair_shared_folder"
          ? "needs_repair"
          : "broken"
      case "not_installed":
      case "needs_runtime":
      case "too_old":
        return "unavailable"
      default:
        return "unknown"
    }
  }
  if (snapshot.auth === "signed_in") return "signed_in"
  if (snapshot.auth === "signed_out") return "signed_out"
  return "sign_in_unknown"
}

/** The default account is named after the agent; an added one by its own
 *  name, or its slug when it has none. */
function accountName(kind: AgentType, instance: InstanceSummary): string {
  if (isDefaultInstanceId(instance.id)) return getAgentLabel(kind)
  if (instance.name) return instance.name
  return parseAgentInstanceId(instance.id)?.slug ?? instance.id
}

/** A preset account runs on its target's sign-in: it has none of its own. */
export function hasOwnSignIn(mode: AccountMode | null): boolean {
  return mode !== "preset"
}

/** Only an account sharing history has a shared folder to repair. */
export function hasSharedFolder(mode: AccountMode | null): boolean {
  return mode === "share_history"
}

export function accountListItem(
  kind: AgentType,
  instance: InstanceSummary,
  snapshot: ReadinessSnapshot | null
): AccountListItem {
  const isDefault = isDefaultInstanceId(instance.id)
  const mode = isDefault ? null : (instance.account_mode ?? null)
  // Absent flags are `false` on the wire (serde skips them when false).
  const enabled = instance.enabled === true
  let status = accountStatus(enabled, snapshot)
  if (status === "needs_repair" && !hasSharedFolder(mode)) status = "broken"
  const asksSignIn = snapshot?.fix === "sign_in" || status === "signed_out"
  return {
    id: instance.id,
    instance,
    isDefault,
    name: accountName(kind, instance),
    color: instance.color ?? null,
    enabled,
    useAsBackup: instance.use_as_backup === true,
    mode,
    readiness: snapshot,
    status,
    offersSignIn: enabled && hasOwnSignIn(mode) && asksSignIn,
    offersRepair:
      hasSharedFolder(mode) && snapshot?.fix === "repair_shared_folder",
  }
}

/**
 * The kind's live accounts as the list shows them: the default one first,
 * then the added ones in their stored (backup) order.
 */
export function accountItems(
  kind: AgentType,
  instances: readonly InstanceSummary[],
  readiness: ReadonlyMap<AgentInstanceId, ReadinessSnapshot>
): AccountListItem[] {
  const live = instancesOfKind(instances, kind).filter(isLive)
  const ordered = [
    ...live.filter((instance) => isDefaultInstanceId(instance.id)),
    ...live.filter((instance) => !isDefaultInstanceId(instance.id)),
  ]
  return ordered.map((instance) =>
    accountListItem(kind, instance, readiness.get(instance.id) ?? null)
  )
}

/**
 * `instances` with the backups in `next`'s order, each taking a place a
 * backup had; every other account keeps its place.
 */
export function reorderBackups(
  instances: readonly InstanceSummary[],
  next: readonly AgentInstanceId[]
): InstanceSummary[] {
  const byId = new Map(instances.map((instance) => [instance.id, instance]))
  const queue = next.filter((id) => byId.has(id))
  const moved = new Set(queue)
  let place = 0
  return instances.map((instance) => {
    if (!moved.has(instance.id)) return instance
    const id = queue[place]
    place += 1
    return byId.get(id) ?? instance
  })
}

/** `instances` with `saved` in its place, or added at the end. */
export function withInstance(
  instances: readonly InstanceSummary[],
  saved: InstanceSummary
): InstanceSummary[] {
  if (!instances.some((instance) => instance.id === saved.id)) {
    return [...instances, saved]
  }
  return instances.map((instance) =>
    instance.id === saved.id ? saved : instance
  )
}

/**
 * A fetched list merged into the held one: in `fetched`'s order when
 * `takeOrder`, else in the held order; each account as fetched when `take`
 * has it, else as held. An account only one side has is kept.
 */
export function mergeInstances(
  held: readonly InstanceSummary[],
  fetched: readonly InstanceSummary[],
  takeOrder: boolean,
  take: ReadonlySet<AgentInstanceId>
): InstanceSummary[] {
  const heldById = new Map(held.map((instance) => [instance.id, instance]))
  const fetchedById = new Map(fetched.map((item) => [item.id, item]))
  const [first, rest] = takeOrder ? [fetched, held] : [held, fetched]
  const ids = new Set([...first, ...rest].map((instance) => instance.id))
  return [...ids].flatMap((id) => {
    const fresh = take.has(id) ? fetchedById.get(id) : undefined
    const version = fresh ?? heldById.get(id) ?? fetchedById.get(id)
    return version ? [version] : []
  })
}

/**
 * Puts answers back in the order they were asked for, per key (an account):
 * a request takes a ticket when it's sent, a pushed change when it arrives,
 * and an answer counts for a key only if nothing with a later ticket has
 * counted for it — an older reply never overwrites a newer reply or push.
 */
export interface AnswerOrder {
  /** The last ticket handed out. */
  issued: number
  /** Per key, the ticket of the answer that counted last. */
  counted: Map<string, number>
}

/** The key the accounts' order counts under (no account id starts `@`). */
export const ACCOUNTS_ORDER_KEY = "@order"

export function answerOrder(): AnswerOrder {
  return { issued: 0, counted: new Map() }
}

export function nextTicket(order: AnswerOrder): number {
  order.issued += 1
  return order.issued
}

/** Whether the answer with `ticket` still counts for `key`; if it does, it
 *  is now the one that counted last. */
export function counts(
  order: AnswerOrder,
  key: string,
  ticket: number
): boolean {
  if ((order.counted.get(key) ?? 0) > ticket) return false
  order.counted.set(key, ticket)
  return true
}

/** The snapshots for `kind`'s accounts the answer with `ticket` may still
 *  show (see `counts`). */
export function freshSnapshots(
  order: AnswerOrder,
  ticket: number,
  snapshots: readonly unknown[],
  kind: AgentType
): ReadinessSnapshot[] {
  const fresh: ReadinessSnapshot[] = []
  for (const raw of snapshots) {
    const snapshot = parseReadinessSnapshot(raw)
    if (!snapshot || instanceKindOf(snapshot.instance) !== kind) continue
    if (counts(order, snapshot.instance, ticket)) fresh.push(snapshot)
  }
  return fresh
}

export function withSnapshots(
  current: ReadonlyMap<AgentInstanceId, ReadinessSnapshot>,
  snapshots: readonly ReadinessSnapshot[]
): ReadonlyMap<AgentInstanceId, ReadinessSnapshot> {
  if (snapshots.length === 0) return current
  const next = new Map(current)
  for (const snapshot of snapshots) next.set(snapshot.instance, snapshot)
  return next
}

/** The choice the add dialog starts on: sharing when the kind offers it
 *  (DESIGN §5A, the default whenever an account exists), else a folder. */
export function defaultAccountMode(
  modes: readonly AccountMode[]
): AccountMode | null {
  if (modes.includes("share_history")) return "share_history"
  if (modes.includes("separate_folder")) return "separate_folder"
  return modes[0] ?? null
}

/**
 * What a new account can share with: for history, an account with a folder
 * of its own (not one that already shares); for a preset, any account but
 * another preset. The default account is always among them.
 */
export function shareTargets(
  mode: AccountMode,
  accounts: readonly AccountListItem[]
): AccountListItem[] {
  if (mode === "separate_folder") return []
  return accounts.filter((account) =>
    mode === "share_history"
      ? account.mode === null || account.mode === "separate_folder"
      : account.mode !== "preset"
  )
}

/** A slug suggested from a name: lowercase ASCII letters, digits and `-`. */
export function slugFromName(name: string): string {
  return name
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+/, "")
    .slice(0, MAX_INSTANCE_SLUG_LEN)
    .replace(/-+$/, "")
}

export type SlugIssue = "empty" | "invalid" | "taken"

/** Why `slug` can't name a new account of `kind`; `null` when it can. Ids
 *  are never used twice, not even after their account was deleted. */
export function slugIssue(
  kind: AgentType,
  slug: string,
  usedIds: ReadonlySet<AgentInstanceId>
): SlugIssue | null {
  if (slug === "") return "empty"
  if (!isValidInstanceSlug(slug)) return "invalid"
  if (usedIds.has(formatAgentInstanceId(kind, slug))) return "taken"
  return null
}

export interface ParsedEnv {
  env: Record<string, string>
  /** 1-based numbers of the lines that aren't `KEY=VALUE`. */
  badLines: number[]
}

/** `KEY=VALUE` lines; blank lines and `#` comments are skipped. */
export function parseEnvLines(text: string): ParsedEnv {
  const env: Record<string, string> = {}
  const badLines: number[] = []
  text.split(/\r?\n/).forEach((raw, index) => {
    const line = raw.trim()
    if (!line || line.startsWith("#")) return
    const at = line.indexOf("=")
    const key = at > 0 ? line.slice(0, at).trim() : ""
    if (!key) {
      badLines.push(index + 1)
      return
    }
    env[key] = line.slice(at + 1).trim()
  })
  return { env, badLines }
}

export function formatEnv(env: Readonly<Record<string, string>>): string {
  return Object.entries(env)
    .map(([key, value]) => `${key}=${value}`)
    .join("\n")
}
