// What the status-bar entry says about remote access as a whole: its colour,
// the number beside it and the problems behind a yellow glyph. Pure, so the
// rules can be read (and tested) in one place.

import type { RelayLinkStatus, RelayStatus } from "@/lib/remote-access/types"

/** Direct access (the web service) as the status bar sees it. */
export type DirectAccessState =
  /** codeg-server: always on, and the reader is using it right now. */
  | { kind: "server" }
  | { kind: "off" }
  | { kind: "running"; bindHost: string; port: number }
  /** Meant to be on but not listening: a start from here failed, or
   *  it was left on and the start at launch found its port taken. */
  | { kind: "problem"; reason: "port_in_use" | "start_failed"; port: number }

/** Why relay access needs attention. */
export type RelayProblem =
  /** The SpaceRing relay is on but nobody is signed in. */
  | "srn_sign_in"
  /** Signed in, but the login predates the relay scope. */
  | "srn_scope"
  /** A self-hosted relay rejected its access key. */
  | "key_rejected"
  /** Another relay stopped until the user acts (removed computer, quota,
   *  not a relay). */
  | "link_error"
  /** Switched on, but no relay is up or on its way up. */
  | "no_relay"

export type LinkTone = "ok" | "busy" | "warn" | "error" | "off"

export type RemoteAccessTone = "online" | "warning" | "idle"

export interface RemoteAccessSummary {
  tone: RemoteAccessTone
  directOnline: boolean
  directProblem: boolean
  relayOn: boolean
  relayOnline: boolean
  relayProblem: RelayProblem | null
  /** Devices in remote use: relay devices online plus direct-access
   *  browsers (counted only while direct access is up). */
  devices: number
}

type SrnAccount = Pick<RelayStatus, "srn">

/** The problem a single relay link has, if any (enabled links only). */
export function linkProblem(
  link: RelayLinkStatus,
  status: SrnAccount
): RelayProblem | null {
  if (!link.enabled) return null
  const code = link.error?.code
  if (link.kind === "srn") {
    const signedOut = !status.srn.signedIn || code === "srn_signed_out"
    if (signedOut) return "srn_sign_in"
    const scope = status.srn.needsScope || code === "srn_needs_scope"
    if (scope) return "srn_scope"
  }
  if (link.state !== "error") return null
  if (code === "key_rejected") return "key_rejected"
  return "link_error"
}

/** A dot colour for one relay link. */
export function linkTone(link: RelayLinkStatus, status: SrnAccount): LinkTone {
  if (!link.enabled || link.state === "off") return "off"
  const problem = linkProblem(link, status)
  if (problem === "srn_sign_in" || problem === "srn_scope") return "warn"
  if (problem) return "error"
  if (link.state === "online") return "ok"
  // Connecting or draining: on its way.
  return "busy"
}

/** A link that serves, or will soon: online, draining towards another, or
 *  connecting without a failure behind it. */
function isUsable(link: RelayLinkStatus): boolean {
  if (!link.enabled) return false
  if (link.state === "online" || link.state === "draining") return true
  return link.state === "connecting" && link.error === null
}

const RELAY_PROBLEM_ORDER: RelayProblem[] = [
  "srn_sign_in",
  "srn_scope",
  "key_rejected",
  "link_error",
]

export function relayProblem(status: RelayStatus): RelayProblem | null {
  if (!status.enabled) return null
  const found = new Set<RelayProblem>()
  for (const link of status.links) {
    const problem = linkProblem(link, status)
    if (problem) found.add(problem)
  }
  for (const problem of RELAY_PROBLEM_ORDER) {
    if (found.has(problem)) return problem
  }
  return status.links.some(isUsable) ? null : "no_relay"
}

function isOnline(link: RelayLinkStatus): boolean {
  return link.enabled && link.state === "online"
}

export function summarizeRemoteAccess(input: {
  direct: DirectAccessState
  relay: RelayStatus | null | undefined
  directClients: number | undefined
}): RemoteAccessSummary {
  const { direct, relay } = input
  const directOnline = direct.kind === "server" || direct.kind === "running"
  const directProblem = direct.kind === "problem"
  let relayOn = false
  let relayOnline = false
  let devices = 0
  if (relay?.enabled) {
    relayOn = true
    relayOnline = relay.links.some(isOnline)
    devices += relay.onlineDevices
  }
  const problem = relay ? relayProblem(relay) : null
  if (directOnline) devices += input.directClients ?? 0

  let tone: RemoteAccessTone = "idle"
  if (directOnline || relayOnline) tone = "online"
  if (directProblem || problem) tone = "warning"

  return {
    tone,
    directOnline,
    directProblem,
    relayOn,
    relayOnline,
    relayProblem: problem,
    devices,
  }
}

/** Whether an address (or bind host) keeps direct access on this machine. */
export function isLoopbackAddress(address: string): boolean {
  return /^(https?:\/\/)?(127\.|localhost\b|\[::1\]|::1\b)/i.test(address)
}

/** The address worth showing first: one other devices can open. */
export function preferredAddress(addresses: readonly string[]): string | null {
  return addresses.find((a) => !isLoopbackAddress(a)) ?? addresses[0] ?? null
}
