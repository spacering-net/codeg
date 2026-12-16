// Pure helpers for the SpaceRing region picker: a region's name in the
// app's language, which regions the menu offers, which one the first-time
// dialog suggests, and the one status line under the picker. Kept free of
// React so the rules are tested on their own.

import { extractAppCommandError } from "@/lib/app-error"
import type {
  RelaySrnRegion,
  RelaySrnRegionStatus,
} from "@/lib/remote-access/types"

import type { StatusTone, Translate } from "./relay-text"

/** The shortest gap between two manual refreshes (the backend keeps the
 *  same gap; this only keeps the button honest about it). */
export const REGION_REFRESH_MIN_INTERVAL_MS = 10_000

/** Turning SpaceRing on before any region was chosen fails with this
 *  detail code; the page then asks for a region. */
export const SRN_REGION_UNSET = "srn_region_unset"

export function isRegionUnsetError(error: unknown): boolean {
  return extractAppCommandError(error)?.detail?.trim() === SRN_REGION_UNSET
}

/** The region's name in the app's language, else its English name. */
export function regionName(region: RelaySrnRegion, locale: string): string {
  return region.names[locale]?.trim() || region.name
}

/** A region id's name; the id itself when the config no longer has it. */
export function regionNameById(
  status: RelaySrnRegionStatus,
  id: string,
  locale: string
): string {
  const region = status.regions.find((r) => r.id === id)
  return region ? regionName(region, locale) : id
}

/** The selected region's name, `null` when none is selected or the config
 *  no longer has it. */
export function selectedRegionName(
  status: RelaySrnRegionStatus | null | undefined,
  locale: string
): string | null {
  if (!status?.selected) return null
  const region = status.regions.find((r) => r.id === status.selected)
  return region ? regionName(region, locale) : null
}

/** "35 ms", "Unreachable", or `null` while not measured. `t` is scoped to
 *  `RemoteAccessSettings`. */
export function regionLatencyText(
  region: RelaySrnRegion,
  t: Translate
): string | null {
  if (region.rttMs !== null) {
    return t("relay.region.rtt", { ms: region.rttMs })
  }
  if (region.reachable === false) return t("relay.region.unreachable")
  return null
}

/** What the menu offers: every region that is not retiring, plus the
 *  selected one even if it is (marked as such). */
export function regionOptions(status: RelaySrnRegionStatus): RelaySrnRegion[] {
  return status.regions.filter((r) => !r.retired || r.id === status.selected)
}

/** The reachable, not retiring region with the lowest latency (the first in
 *  config order on a tie), or `null` when none was measured reachable. */
export function fastestRegion(regions: RelaySrnRegion[]): string | null {
  let best: string | null = null
  let bestRtt = Infinity
  for (const region of regions) {
    if (region.retired || region.reachable !== true) continue
    if (region.rttMs === null || region.rttMs >= bestRtt) continue
    best = region.id
    bestRtt = region.rttMs
  }
  return best
}

export interface RegionStatusLine {
  kind: "switching" | "switchFailed" | "retired" | "missing" | "refreshFailed"
  tone: StatusTone
  text: string
}

/**
 * The one line under the picker, most pressing first: a switch under way,
 * a switch that failed, the selected region retiring or gone, the region
 * list not refreshed. `null` when all is well — the connection state stays
 * on the SpaceRing row, and the node is never shown. `pendingTo` is a
 * switch this window asked for that the status does not show yet.
 */
export function regionStatusLine(
  status: RelaySrnRegionStatus,
  locale: string,
  t: Translate,
  pendingTo: string | null = null
): RegionStatusLine | null {
  const name = (id: string) => regionNameById(status, id, locale)
  const switchingTo = status.switching?.to ?? pendingTo
  if (switchingTo) {
    return {
      kind: "switching",
      tone: "busy",
      text: t("relay.region.status.switching", { name: name(switchingTo) }),
    }
  }
  // A region gone from the service needs another choice, whatever else
  // happened before.
  if (status.selectedState === "missing") {
    return {
      kind: "missing",
      tone: "error",
      text: t("relay.region.status.missing"),
    }
  }
  const last = status.lastSwitch
  // Only while the region it left in place is still the selected one: a
  // later choice (made offline, which records no switch) makes it history.
  if (last && !last.ok && last.from === status.selected) {
    return {
      kind: "switchFailed",
      tone: "error",
      text: last.from
        ? t("relay.region.status.switchFailed", { name: name(last.from) })
        : t("relay.region.status.switchFailedTo", { name: name(last.to) }),
    }
  }
  if (status.selectedState === "retired" && status.selected) {
    return {
      kind: "retired",
      tone: "warn",
      text: t("relay.region.status.retired", { name: name(status.selected) }),
    }
  }
  if (status.refreshError) {
    return {
      kind: "refreshFailed",
      tone: "warn",
      text: t("relay.region.status.refreshFailed"),
    }
  }
  return null
}
