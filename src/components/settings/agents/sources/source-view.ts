// What the list, the preview and the questions say of an agent's sources,
// worked out from what the backend answered. Nothing here asks for anything.

import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type Billing,
  type KindSources,
  type PickOutcome,
  type ReadinessSnapshot,
  type SourcePolicy,
  type SourceSummary,
} from "@/lib/agent-contract"
import { findPreset } from "@/lib/provider-presets"
import {
  accountWindows,
  nativeProviderLabel,
  sourceStatus,
  usageReportOf,
  type SourceStatus,
} from "@/lib/source-label"
import type { UsageLimitsSnapshot, UsageReport } from "@/lib/types"

import { mainModelOf } from "./source-models"

/** One source as the section shows it. */
export interface SourceItem {
  source: SourceSummary
  /** Its name everywhere. */
  name: string
  /** What it is beside that name: the account, the model, the host. */
  sub: string | null
  status: SourceStatus
  /** The last reading of its limits or balance. */
  report: UsageReport | null
}

export interface ItemsInput {
  snapshots: readonly ReadinessSnapshot[]
  usage: UsageLimitsSnapshot | null
  now: number
  label: (source: SourceSummary) => string
}

export function itemsOf(
  current: KindSources,
  { snapshots, usage, now, label }: ItemsInput
): SourceItem[] {
  return current.sources.map((source) => {
    const name = label(source)
    const readiness = snapshots.find((one) => one.instance === source.id)
    return {
      source,
      name,
      sub: subOf(current.kind, source, name),
      status: sourceStatus(source, readiness ?? null, usage, now),
      report: usageReportOf(usage, source.id),
    }
  })
}

function subOf(
  kind: KindSources["kind"],
  source: SourceSummary,
  name: string
): string | null {
  const { provider } = source
  const known = [
    source.account,
    provider && (source.default_model || mainModelOf(kind, provider.model)),
    source.host,
    source.key_hint && `…${source.key_hint}`,
    source.native_provider && nativeProviderLabel(kind, source.native_provider),
  ]
  // A name made of one of them says it already: "API key …a1b2".
  return known.find((text) => text && !name.includes(text)) || null
}

/** The agents that keep several providers of their own. */
const WITH_PROVIDERS: ReadonlySet<string> = new Set(["open_code", "pi"])

export function keepsProviders(kind: KindSources["kind"]): boolean {
  return WITH_PROVIDERS.has(kind)
}

/** The agents whose login is found again beside a key in their settings. */
const FINDS_LOGIN: ReadonlySet<string> = new Set(["claude_code", "codex"])

/** A key of the agent's vendor, rather than an account it is signed in to. */
export function isVendorKey(source: SourceSummary): boolean {
  return source.source_type === "login" && source.by_key === true
}

/** The kind's own settings hold a key or an address. */
function isOwnKey(source: SourceSummary): boolean {
  return source.source_type === "own" && source.by_key === true
}

/** That key can be kept as a model provider the agent can use. */
export function canBeProvider(
  { add }: KindSources,
  source: SourceSummary
): boolean {
  return isOwnKey(source) && Boolean(add.protocols?.length)
}

/** There is an account to be signed in to. */
export function hasSignIn(source: SourceSummary): boolean {
  if (source.source_type === "own") return !isOwnKey(source)
  return source.source_type === "login" && !isVendorKey(source)
}

/** How it charges, where that can be told: a key by use, unless its provider
 *  is known to sell a plan. */
export function billingOf(source: SourceSummary): Billing | null {
  const { provider } = source
  if (provider) {
    return provider.billing ?? findPreset(provider.preset_id)?.billing ?? null
  }
  return isVendorKey(source) || isOwnKey(source) ? "metered" : null
}

/** Nothing known keeps it from being used now. */
export function isUsable({ status }: SourceItem): boolean {
  return (
    status.type === "ready" ||
    status.type === "unknown" ||
    status.type === "checking"
  )
}

/** When its tightest window starts over. */
function resetOf(item: SourceItem, now: number): string | null {
  const windows = accountWindows(item.report).filter(
    ({ resets_at }) => resets_at !== null && Date.parse(resets_at) > now
  )
  if (windows.length === 0) return null
  return windows.reduce((tightest, window) =>
    window.used_percent > tightest.used_percent ? window : tightest
  ).resets_at
}

/** At least one says how much is left of it: without that, neither "most
 *  left" nor "resets first" nor a share kept back means anything. */
export function quotaIsRead(items: readonly SourceItem[]): boolean {
  return items.some(({ report }) => accountWindows(report).length > 0)
}

/** Nothing can start on it until its provider is changed. With nothing better
 *  left the backend names it all the same, for the start to say why. */
function startsNowhere({ status }: SourceItem): boolean {
  return status.type === "no_address"
}

/** What a new conversation starts on, for the first line of the preview. */
export type StartLine =
  | { type: "picked"; item: SourceItem }
  /** They could be used, but none of them by itself. */
  | { type: "ask"; names: string[] }
  | { type: "all_off" }
  | { type: "none" }

export function startLine(
  next: PickOutcome,
  items: readonly SourceItem[]
): StartLine | null {
  switch (next.type) {
    case "picked": {
      const item = items.find(({ source }) => source.id === next.instance)
      if (!item) return null
      return startsNowhere(item) ? { type: "none" } : { type: "picked", item }
    }
    case "ask_user": {
      const names = items
        .filter((item) => next.candidates.includes(item.source.id))
        .filter((item) => !startsNowhere(item))
        .map(({ name }) => name)
      return names.length > 0 ? { type: "ask", names } : { type: "none" }
    }
    case "no_source":
      if (next.why.type === "not_set_up") return null
      return next.why.type === "all_off"
        ? { type: "all_off" }
        : { type: "none" }
    case "unknown":
      return null
  }
}

/** A service with models of its own is only switched to unasked once it is
 *  said which one to go on with there. */
function canGoOnUnasked(source: SourceSummary): boolean {
  if (source.source_type !== "provider" || source.fallback_model) return true
  const kind = parseAgentInstanceId(source.id)?.kind
  return !kind || mainModelOf(kind, source.provider?.model) === null
}

/** What happens once a source can't be used any more, for the second line. */
export type AfterLine =
  | { type: "switch"; to: SourceItem }
  | { type: "ask"; to: SourceItem }
  | { type: "nothing_else" }
  /** `until`: when it starts over, where that is known. */
  | { type: "wait"; until: string | null }
  /** Paid by use: there is no reset to wait for. */
  | { type: "no_reset" }
  | { type: "stop" }

/**
 * What the rules do when `from` is out, as things are now. The same order as
 * the backend's: the ones used automatically first, then the others, which
 * are only asked about. `byLeft`: the backend's order of the most left.
 */
export function afterLine(
  from: SourceItem,
  items: readonly SourceItem[],
  policy: SourcePolicy,
  now: number,
  byLeft: readonly AgentInstanceId[] = []
): AfterLine {
  if (policy.when_out === "stop") return { type: "stop" }
  if (policy.when_out === "wait_for_reset") {
    const until = resetOf(from, now)
    if (!until && billingOf(from.source) === "metered") {
      return { type: "no_reset" }
    }
    return { type: "wait", until }
  }
  const others = items.filter((item) => item !== from && isUsable(item))
  const automatic = others.filter(
    ({ source }) => source.auto_use && canGoOnUnasked(source)
  )
  if (policy.when_out === "switch_most_left") {
    automatic.sort(
      (a, b) => placeIn(byLeft, a.source.id) - placeIn(byLeft, b.source.id)
    )
  }
  const best = automatic[0]
  if (best) {
    return { type: policy.when_out === "ask" ? "ask" : "switch", to: best }
  }
  const byHand = others[0]
  return byHand ? { type: "ask", to: byHand } : { type: "nothing_else" }
}

/**
 * Whether adding `added` leaves something to ask: it is the agent's second
 * one, and the answer would change what happens when one can't be used. With
 * a third the user has made up their mind.
 */
export function asksAboutUse(
  current: KindSources,
  added: SourceSummary
): boolean {
  if (current.sources.length !== 2) return false
  const { when_out } = current.policy
  if (when_out === "wait_for_reset" || when_out === "stop") return false
  return when_out === "ask" || !added.auto_use
}

/**
 * Removing `source` takes the agent's own settings out of the list as well:
 * they are the same account or key, and would be there in its place.
 */
export function takesOwnAlong(
  { kind, removed }: KindSources,
  source: SourceSummary
): boolean {
  return (
    source.source_type !== "own" &&
    source.in_terminal === true &&
    !removed?.some(({ id }) => id === kind)
  )
}

/** The row of the agent's own settings, which leaves the list once the
 *  terminal uses another one: the two are the same then. */
export interface OwnBefore {
  name: string
  /** How to have it all the same: a key kept as a provider before, a login
   *  added again afterwards. `null`: not known. */
  keep: "as_provider" | "add_again" | null
}

/** `null`: none leaves. Settings that keep several providers are never the
 *  same as one of them. */
export function ownBefore(
  current: KindSources,
  items: readonly SourceItem[]
): OwnBefore | null {
  if (keepsProviders(current.kind)) return null
  const own = items.find(({ source }) => source.source_type === "own")
  if (!own) return null
  const { source, name } = own
  if (canBeProvider(current, source)) return { name, keep: "as_provider" }
  const foundAgain =
    !isOwnKey(source) &&
    source.account !== undefined &&
    FINDS_LOGIN.has(current.kind)
  return { name, keep: foundAgain ? "add_again" : null }
}

/** Where `ids` has `id`; after them all when it doesn't. */
function placeIn(ids: readonly AgentInstanceId[], id: AgentInstanceId): number {
  const at = ids.indexOf(id)
  return at === -1 ? ids.length : at
}

/** `sources` in the order of `ids`; those it doesn't name go last. */
export function inOrder<T extends { id: AgentInstanceId }>(
  sources: readonly T[],
  ids: readonly AgentInstanceId[]
): T[] {
  return [...sources].sort((a, b) => placeIn(ids, a.id) - placeIn(ids, b.id))
}

/** Moves one id by `step` places. */
export function moved<T>(list: readonly T[], one: T, step: 1 | -1): T[] {
  const from = list.indexOf(one)
  const to = from + step
  if (from === -1 || to < 0 || to >= list.length) return [...list]
  const next = [...list]
  next.splice(from, 1)
  next.splice(to, 0, one)
  return next
}
