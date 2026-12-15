// Pure helpers for the Remote access page: which words describe a relay
// link, a failed relay call or a device's per-relay quota, and how the
// overview counts what is reachable. Kept free of React so the rules are
// tested on their own.

import { extractAppCommandError, toErrorMessage } from "@/lib/app-error"
import type {
  OwnRelayProblem,
  RelayDevice,
  RelayErrorCode,
  RelayLinkStatus,
  RelayStatus,
} from "@/lib/remote-access/types"

/** Status dot tones, shared by the overview chips and the rows. */
export type StatusTone = "ok" | "warn" | "busy" | "error" | "off"

export const OWN_RELAY_PROBLEMS: readonly OwnRelayProblem[] = [
  "invalid_link",
  "not_https",
  "unreachable",
  "certificate",
  "not_a_relay",
  "unsupported_version",
  "no_access_key_mode",
  "key_rejected",
  "duplicate",
  "too_many",
]

export const RELAY_ERROR_CODES: readonly RelayErrorCode[] = [
  "srn_signed_out",
  "srn_needs_scope",
  "srn_host_removed",
  "srn_host_limit",
  "srn_host_taken",
  "key_rejected",
  "not_a_relay",
  "unreachable",
  "other",
]

/** The `OwnRelayProblem` a failed `addOwnRelay` carries in its detail, if
 *  it is one this page knows. */
export function ownRelayProblemOf(error: unknown): OwnRelayProblem | null {
  const detail = extractAppCommandError(error)?.detail?.trim()
  return detail && (OWN_RELAY_PROBLEMS as readonly string[]).includes(detail)
    ? (detail as OwnRelayProblem)
    : null
}

/** The `RelayErrorCode` a failed relay command carries in its detail (the
 *  SpaceRing switch reports `srn_*` this way), if it is one. */
export function relayErrorCodeOf(error: unknown): RelayErrorCode | null {
  const detail = extractAppCommandError(error)?.detail?.trim()
  return detail && (RELAY_ERROR_CODES as readonly string[]).includes(detail)
    ? (detail as RelayErrorCode)
    : null
}

export type Translate = (
  key: string,
  values?: Record<string, string | number>
) => string

/** A failed relay command, in words: the known detail codes translated,
 *  anything else as the backend said it. `t` is scoped to
 *  `RemoteAccessSettings`. */
export function relayCommandErrorMessage(error: unknown, t: Translate): string {
  const code = relayErrorCodeOf(error)
  if (code) return t(`relay.linkError.${code}`)
  return t("errors.generic", { message: toErrorMessage(error) })
}

export function srnLinkOf(
  status: RelayStatus | null | undefined
): RelayLinkStatus | null {
  return status?.links.find((link) => link.kind === "srn") ?? null
}

export function ownLinksOf(
  status: RelayStatus | null | undefined
): RelayLinkStatus[] {
  return status?.links.filter((link) => link.kind === "own") ?? []
}

/** Relays that can take a device right now: relay access on, the link on
 *  and logged in. */
export function onlineRelayLinks(
  status: RelayStatus | null | undefined
): RelayLinkStatus[] {
  if (!status?.enabled) return []
  return status.links.filter((link) => link.enabled && link.state === "online")
}

export function linkTone(link: RelayLinkStatus): StatusTone {
  if (!link.enabled) return "off"
  switch (link.state) {
    case "off":
      return "off"
    case "online":
      return "ok"
    case "connecting":
    case "draining":
      return "busy"
    case "error":
      return link.error?.code === "srn_signed_out" ||
        link.error?.code === "srn_needs_scope"
        ? "warn"
        : "error"
  }
}

/** One line for a link's state. `t` is scoped to `RemoteAccessSettings`. */
export function linkStateText(link: RelayLinkStatus, t: Translate): string {
  if (!link.enabled || link.state === "off") return t("relay.linkState.off")
  if (link.state === "error") {
    return t(`relay.linkError.${link.error?.code ?? "other"}`)
  }
  if (link.state === "connecting" && link.error) {
    // Still retrying, but the last attempt failed: say why, not just
    // "connecting", so a relay that never comes up is not a mystery.
    return t(`relay.linkError.${link.error.code}`)
  }
  return t(`relay.linkState.${link.state}`)
}

/** The display name of a relay: SpaceRing's in the user's language, a
 *  self-hosted one as the user named it. */
export function relayDisplayName(link: RelayLinkStatus, t: Translate): string {
  return link.kind === "srn" ? t("relay.hosted.shortName") : link.name
}

/** What a device's quota exclusions mean for it, or `null` when it can use
 *  every relay. */
export function deviceQuotaNote(
  device: RelayDevice,
  status: RelayStatus | null | undefined,
  t: Translate
): string | null {
  if (device.excludedFrom.length === 0 || !status) return null
  const byId = new Map(status.links.map((link) => [link.id, link]))
  const excludedIds = new Set(device.excludedFrom.map((e) => e.relayId))
  const excluded = device.excludedFrom
    .map((e) => byId.get(e.relayId))
    .filter((link): link is RelayLinkStatus => link !== undefined)
    .map((link) => relayDisplayName(link, t))
  if (excluded.length === 0) return null
  const usable = status.links
    .filter((link) => link.enabled && !excludedIds.has(link.id))
    .map((link) => relayDisplayName(link, t))
  const separator = t("listSeparator")
  return usable.length > 0
    ? t("devices.paired.onlyVia", {
        relays: usable.join(separator),
        excluded: excluded.join(separator),
      })
    : t("devices.paired.noRelayRoom", { excluded: excluded.join(separator) })
}

/** A tier and its limits, e.g. "Free: 2 computers, 4 devices each". */
export function tierText(link: RelayLinkStatus, t: Translate): string | null {
  if (!link.tier) return null
  const tierName =
    link.tier === "free"
      ? t("relay.hosted.tierFree")
      : link.tier === "paid"
        ? t("relay.hosted.tierPaid")
        : link.tier
  if (!link.limits) return tierName
  return t("relay.hosted.tierLimits", {
    tier: tierName,
    hosts: link.limits.hosts,
    devices: link.limits.devices,
  })
}

/** A guess at the kind of device from its user agent, for the row icon. */
export function deviceKind(userAgent: string): "phone" | "computer" {
  return /iPhone|iPad|iPod|Android|Mobile/i.test(userAgent)
    ? "phone"
    : "computer"
}
