// Pure helpers for the Remote access page: which words describe a relay
// link, a failed relay call or a device's per-relay quota, and what stands
// in SpaceRing's way. Kept free of React so the rules are
// tested on their own.

import {
  extractAppCommandError,
  isNotFoundError,
  toErrorMessage,
} from "@/lib/app-error"
import type {
  DirectDevice,
  OwnRelayProblem,
  RelayDevice,
  RelayErrorCode,
  RelayLinkStatus,
  RelayStatus,
} from "@/lib/remote-access/types"

/** Status dot tones, shared by the status card and the rows. */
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
  "identity_unavailable",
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

/** Detail codes a relay command fails with that are not about a link:
 *  a region the config no longer has (or is retiring), relay access not
 *  started yet, and a caller on direct access with its own device token
 *  rather than the shared access token. */
export const RELAY_COMMAND_ERROR_CODES = [
  "srn_region_unknown",
  "srn_region_retired",
  "relay_unavailable",
  "shared_token_required",
] as const

export type RelayCommandErrorCode = (typeof RELAY_COMMAND_ERROR_CODES)[number]

function relayCommandErrorCodeOf(error: unknown): RelayCommandErrorCode | null {
  const detail = extractAppCommandError(error)?.detail?.trim()
  return detail &&
    (RELAY_COMMAND_ERROR_CODES as readonly string[]).includes(detail)
    ? (detail as RelayCommandErrorCode)
    : null
}

/** A failed relay command, in words: the known detail codes translated, a
 *  device or request no longer there said so, anything else as the backend
 *  said it. Never "retrying" — a command that failed is not retried (that is
 *  a link's state, `linkStateText`). `t` is scoped to
 *  `RemoteAccessSettings`. */
export function relayCommandErrorMessage(error: unknown, t: Translate): string {
  return (
    knownRelayCommandErrorMessage(error, t) ??
    t("errors.generic", { message: toErrorMessage(error) })
  )
}

/** {@link relayCommandErrorMessage} for the failures it has words for (a
 *  known detail code, or a target no longer there); `null` for the rest,
 *  for a caller that says those in its own words rather than the backend's.
 *  `t` is scoped to `RemoteAccessSettings`. */
export function knownRelayCommandErrorMessage(
  error: unknown,
  t: Translate
): string | null {
  const code = relayErrorCodeOf(error) ?? relayCommandErrorCodeOf(error)
  if (code) return t(`relay.commandError.${code}`)
  if (isNotFoundError(error)) return t("relay.commandError.not_found")
  return null
}

/** Turning SpaceRing on failed: why, in words that say it did not turn on
 *  (the link's own words are about a link that is on and retrying). */
export function srnEnableErrorMessage(error: unknown, t: Translate): string {
  const code = relayErrorCodeOf(error)
  if (code) return t(`relay.enableError.${code}`)
  return relayCommandErrorMessage(error, t)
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

/** Relays that can take a device right now: the link on and logged in. */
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

/** The SpaceRing account as the expanded SpaceRing row words it, e.g.
 *  "xggz · Free · Up to 2 computers, 4 devices each" — the parts it has. */
export function srnAccountText(
  status: RelayStatus,
  link: RelayLinkStatus | null,
  t: Translate
): string | null {
  const parts: string[] = []
  const name = status.srn.displayName?.trim()
  if (name) parts.push(name)
  if (link?.tier) {
    parts.push(
      link.tier === "free"
        ? t("relay.hosted.tierFree")
        : link.tier === "paid"
          ? t("relay.hosted.tierPaid")
          : link.tier
    )
  }
  if (link?.limits) {
    parts.push(
      t("relay.hosted.limits", {
        hosts: link.limits.hosts,
        devices: link.limits.devices,
      })
    )
  }
  return parts.length > 0 ? parts.join(" · ") : null
}

/**
 * What stops SpaceRing, switched on, from carrying devices until the user
 * acts — and so what the status card and the SpaceRing row put first:
 * signed out, the sign-in lacking the relay scope, the region gone from the
 * service, or SpaceRing having stopped this computer's link (removed in the
 * console, over the account's computers, registered elsewhere). `null` when
 * SpaceRing is off or merely connecting.
 */
export type SrnIssue =
  | { kind: "signIn" }
  | { kind: "scope" }
  | { kind: "region" }
  | {
      kind: "stopped"
      code: "srn_host_removed" | "srn_host_limit" | "srn_host_taken"
    }

export function srnIssueOf(
  status: RelayStatus | null | undefined
): SrnIssue | null {
  const link = srnLinkOf(status)
  if (!status || !link?.enabled) return null
  const code = link.error?.code
  if (!status.srn.signedIn || code === "srn_signed_out") {
    return { kind: "signIn" }
  }
  if (status.srn.needsScope || code === "srn_needs_scope") {
    return { kind: "scope" }
  }
  if (status.srnRegion.selectedState === "missing") return { kind: "region" }
  if (
    link.state === "error" &&
    (code === "srn_host_removed" ||
      code === "srn_host_limit" ||
      code === "srn_host_taken")
  ) {
    return { kind: "stopped", code }
  }
  return null
}

/** The host of a relay or direct-access address (`relay.example.com`,
 *  `192.168.1.10:3080`), or the address itself if it is not a URL. */
export function hostOf(address: string): string {
  try {
    return new URL(address).host || address
  } catch {
    return address
  }
}

/** A guess at the kind of device from its user agent, for the row icon:
 *  the Codeg app says which phone it runs on (`CodegMobile/2.0.0 (iOS 18.2;
 *  iPhone17,3)`, `(Android 16; Pixel 10)`). */
export function deviceKind(
  userAgent: string
): "ios" | "android" | "phone" | "computer" {
  const app = /^CodegMobile\/\S+ \((iOS|iPadOS|Android)\b/.exec(userAgent)
  if (app) return app[1] === "Android" ? "android" : "ios"
  return /iPhone|iPad|iPod|Android|Mobile/i.test(userAgent)
    ? "phone"
    : "computer"
}

/** A phone reached both ways: its relay device and the direct-access device
 *  in the same device group, shown as one. */
export interface DeviceGroupRow {
  relay: RelayDevice
  /** Its direct-access device, when the phone has one. */
  direct: DirectDevice | null
}

/** The device lists as rows: each relay device with the direct-access
 *  device of its group, and the direct-access devices left over. */
export function pairDeviceGroups(
  relay: readonly RelayDevice[],
  direct: readonly DirectDevice[]
): { relay: DeviceGroupRow[]; direct: DirectDevice[] } {
  const byGroup = new Map<string, DirectDevice>()
  for (const device of direct) {
    if (device.group && !byGroup.has(device.group)) {
      byGroup.set(device.group, device)
    }
  }
  const paired = new Set<number>()
  const rows = relay.map((device) => {
    const sibling = device.group ? byGroup.get(device.group) : undefined
    if (sibling && !paired.has(sibling.id)) {
      paired.add(sibling.id)
      return { relay: device, direct: sibling }
    }
    return { relay: device, direct: null }
  })
  return {
    relay: rows,
    direct: direct.filter((device) => !paired.has(device.id)),
  }
}
