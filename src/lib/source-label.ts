import type { useTranslations } from "next-intl"

import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type KindSources,
  type OutReason,
  type ReadinessSnapshot,
  type SourceSummary,
} from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import { piProviderLabel } from "@/lib/pi-providers"
import type {
  AgentType,
  UsageLimitsSnapshot,
  UsageReport,
  UsageWindow,
} from "@/lib/types"
import { figuresOf, resetClock } from "@/lib/usage-limits/format"

/** `useTranslations("Sources.label")`. */
export type SourceLabelT = ReturnType<typeof useTranslations<"Sources.label">>

/** What is shown of a source: enough of it to name it. */
type Named = Pick<
  SourceSummary,
  | "id"
  | "source_type"
  | "name"
  | "account"
  | "provider"
  | "native_provider"
  | "host"
  | "key_hint"
  | "by_key"
>

/** What a provider the CLI keeps itself is called. Pi gives only its id. */
export function nativeProviderLabel(kind: AgentType, id: string): string {
  return kind === "pi" ? piProviderLabel(id) : id
}

/**
 * A source as people know it: the user's own name for it, else the account it
 * is signed in to, its provider or the host it talks to. `kindName` is the
 * agent's name, for a login that doesn't say whose it is.
 */
export function sourceLabel(
  source: Named,
  kindName: string,
  t: SourceLabelT
): string {
  const kind = parseAgentInstanceId(source.id)?.kind
  const known =
    source.name ||
    source.account ||
    source.provider?.name ||
    (kind &&
      source.native_provider &&
      nativeProviderLabel(kind, source.native_provider)) ||
    source.host
  if (known) return known
  if (source.key_hint) return t("key", { hint: source.key_hint })
  if (source.source_type === "own") return t("own")
  // Too short a key to show the end of.
  if (source.by_key) return t("anyKey")
  if (source.source_type === "login") return t("login", { agent: kindName })
  return slugOf(source.id)
}

function slugOf(id: AgentInstanceId): string {
  return parseAgentInstanceId(id)?.slug ?? id
}

/**
 * The source of an id, among the listed and the removed ones. The kind's own
 * settings are the listed one that stands for them, while they are left out.
 */
export function findSource(
  kinds: readonly KindSources[] | null,
  id: AgentInstanceId
): SourceSummary | null {
  const kind = parseAgentInstanceId(id)?.kind
  const of = kinds?.find((entry) => entry.kind === kind)
  if (!of) return null
  const byId = (wanted: AgentInstanceId) =>
    of.sources.find((source) => source.id === wanted)
  return (
    byId(id) ??
    (id === of.kind && of.own_as ? byId(of.own_as) : undefined) ??
    of.removed?.find((source) => source.id === id) ??
    null
  )
}

/** {@link sourceLabel} of an id; its slug (the agent's name for its own
 *  settings) while nothing is known of it. */
export function sourceLabelOf(
  kinds: readonly KindSources[] | null,
  id: AgentInstanceId,
  t: SourceLabelT
): string {
  const parsed = parseAgentInstanceId(id)
  if (!parsed) return id
  const agent = getAgentLabel(parsed.kind)
  const source = findSource(kinds, id)
  if (source) return sourceLabel(source, agent, t)
  return parsed.slug ?? agent
}

/** How it gets in: enough of a source to tell a login from a key. */
type Access = Pick<SourceSummary, "source_type" | "by_key">

/** A key of the agent's vendor, rather than an account it is signed in to. */
export function isVendorKey({ source_type, by_key }: Access): boolean {
  return source_type === "login" && by_key === true
}

/** The kind's own settings hold a key or an address. */
export function isOwnKey({ source_type, by_key }: Access): boolean {
  return source_type === "own" && by_key === true
}

/** There is an account to be signed in to. */
export function hasSignIn(source: Access): boolean {
  if (source.source_type === "own") return !isOwnKey(source)
  return source.source_type === "login" && !isVendorKey(source)
}

/** Whether a new key can be entered in Codeg: not one a CLI's own settings
 *  hold, or one of its own providers. */
export function keyIsOurs(source: Access): boolean {
  return source.source_type === "provider" || isVendorKey(source)
}

/** The one thing to know about a source now. */
export type SourceStatus =
  | { type: "ready" }
  /** Turned off. */
  | { type: "off" }
  | { type: "signed_out" }
  /** Its key isn't accepted. */
  | { type: "key_refused" }
  /** Its provider's key is missing. */
  | { type: "no_key" }
  | { type: "no_balance" }
  /** It can't be reached. */
  | { type: "service_down" }
  /** Its provider has no address in a format the agent can use. */
  | { type: "no_address" }
  /** Nothing left of its allowance, until then when that is known. */
  | { type: "used_up"; until?: string }
  /** Its shared folder needs a repair. */
  | { type: "needs_repair" }
  | { type: "checking" }
  /** Whether it is signed in can't be told. Never shown as signed out. */
  | { type: "unknown" }

/** What keeps a source from being let in. */
export type ShutOut = "signed_out" | "key_refused" | "no_key"
export type OutCause = OutReason | ShutOut

type AccessKey = Access & Pick<SourceSummary, "key_hint" | "provider">

/** Only an account is signed in to: anything else has a key, which is refused
 *  or missing. */
export function shutOutBy(source: AccessKey): ShutOut {
  if (hasSignIn(source)) return "signed_out"
  // A key may be too short for a hint.
  const hasKey = source.provider?.has_key || source.key_hint
  return source.source_type === "provider" && !hasKey ? "no_key" : "key_refused"
}

/** Why a source is out, by what it gets in with: agents report a refused key
 *  as a sign-in that is needed, too. */
export function outCause(
  reason: OutReason,
  source: AccessKey | null
): OutCause {
  if (!source) return reason
  const isShutOut =
    reason === "signed_out" || (reason === "key_refused" && !hasSignIn(source))
  return isShutOut ? shutOutBy(source) : reason
}

/** The usage report of a source; `null` when none is read for it. */
export function usageReportOf(
  usage: UsageLimitsSnapshot | null,
  id: AgentInstanceId
): UsageReport | null {
  return usage?.reports.find((report) => report.sources?.includes(id)) ?? null
}

/** The windows that meter the whole account, not one model, one way in or
 *  the extra usage a plan may be topped up with. */
export function accountWindows(report: UsageReport | null): UsageWindow[] {
  const figures = report ? figuresOf(report.state) : null
  return (figures?.windows ?? []).filter(
    (window) =>
      window.model_scope.length === 0 &&
      !window.id.startsWith("weekly_surface:") &&
      window.id !== "monthly_spend"
  )
}

/**
 * Whether `report` says nothing is left, and until when. All spent windows
 * must reset before a turn runs again, so the latest reset counts; one whose
 * reset has passed is an old reading. A balance counts only for an account
 * that is paid by use alone: a plan's extra usage may well be empty.
 */
function usedUp(report: UsageReport, now: number): SourceStatus | null {
  const figures = figuresOf(report.state)
  if (!figures) return null
  if (figures.windows.length === 0) {
    const empty =
      figures.balances.length > 0 &&
      figures.balances.every(
        ({ remaining }) => remaining !== null && remaining <= 0
      )
    return empty ? { type: "used_up" } : null
  }
  let spent = false
  let latest = 0
  for (const window of accountWindows(report)) {
    if (window.used_percent < 100) continue
    const at = window.resets_at ? Date.parse(window.resets_at) : NaN
    if (at <= now) continue
    spent = true
    if (!Number.isNaN(at)) latest = Math.max(latest, at)
  }
  if (!spent) return null
  return latest === 0
    ? { type: "used_up" }
    : { type: "used_up", until: new Date(latest).toISOString() }
}

/**
 * The combined status of a source: from its own switch, its readiness and its
 * usage report. What is wrong with the agent itself (not installed, too old)
 * is the agent's to say, not each of its sources'.
 */
export function sourceStatus(
  source: Pick<
    SourceSummary,
    | "id"
    | "source_type"
    | "enabled"
    | "by_key"
    | "key_hint"
    | "provider"
    | "no_address"
    | "out"
  >,
  readiness: ReadinessSnapshot | null,
  usage: UsageLimitsSnapshot | null,
  now: number = Date.now()
): SourceStatus {
  if (source.enabled !== true) return { type: "off" }
  if (source.no_address) return { type: "no_address" }
  if (readiness?.fix === "repair_shared_folder") return { type: "needs_repair" }
  if (readiness?.auth === "signed_out") return { type: shutOutBy(source) }
  if (source.out) return { type: source.out }
  const report = usageReportOf(usage, source.id)
  const spent = report ? usedUp(report, now) : null
  if (spent) return spent
  if (!readiness || readiness.launch.type === "checking") {
    return { type: "checking" }
  }
  return hasSignIn(source) && readiness.auth === "unknown"
    ? { type: "unknown" }
    : { type: "ready" }
}

/** `useTranslations("Sources.status")`. */
export type SourceStatusT = ReturnType<typeof useTranslations<"Sources.status">>

/** A status in words: "Ready", "Used up, resets 14:30". */
export function sourceStatusText(
  status: SourceStatus,
  t: SourceStatusT,
  locale: string,
  now: number = Date.now()
): string {
  if (status.type !== "used_up") return t(status.type)
  if (!status.until) return t("used_up")
  return t("used_up_until", {
    time: resetClock(Date.parse(status.until), now, locale),
  })
}
