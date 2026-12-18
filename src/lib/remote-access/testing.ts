// Test fixtures for the remote-access types (imported by tests only).

import type { RelaySrnRegion, RelaySrnRegionStatus } from "./types"

export function srnRegion(
  overrides: Partial<RelaySrnRegion> = {}
): RelaySrnRegion {
  return {
    id: "cn",
    name: "Mainland China",
    names: { "zh-CN": "中国大陆" },
    rttMs: null,
    reachable: null,
    retired: false,
    ...overrides,
  }
}

/** No region chosen yet and no list: what a fresh install reports. */
export function srnRegionStatus(
  overrides: Partial<RelaySrnRegionStatus> = {}
): RelaySrnRegionStatus {
  return {
    selected: null,
    selectedState: "unset",
    switching: null,
    lastSwitch: null,
    node: null,
    regions: [],
    rev: 1,
    refreshedAt: null,
    refreshError: null,
    ...overrides,
  }
}
