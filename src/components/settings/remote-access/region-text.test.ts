import { describe, expect, it } from "vitest"

import type { RelaySrnRegionStatus } from "@/lib/remote-access/types"
import { srnRegion, srnRegionStatus } from "@/lib/remote-access/testing"

import {
  fastestRegion,
  isRegionUnsetError,
  regionLatencyText,
  regionName,
  regionOptions,
  regionStatusLine,
  selectedRegionName,
} from "./region-text"

const t = (key: string, values?: Record<string, string | number>) =>
  values ? `${key}:${JSON.stringify(values)}` : key

const CN = srnRegion({ id: "cn", name: "Mainland China", rttMs: 35 })
const JP = srnRegion({
  id: "jp",
  name: "Japan",
  names: { "zh-CN": "日本" },
  rttMs: 82,
  reachable: true,
})
const US = srnRegion({ id: "us", name: "United States", names: {} })
const EU = srnRegion({ id: "eu", name: "Europe", names: {}, retired: true })

const BASE = srnRegionStatus({
  selected: "cn",
  selectedState: "ok",
  regions: [CN, JP, EU],
})

function line(
  overrides: Partial<RelaySrnRegionStatus>,
  locale = "en",
  pending: string | null = null
) {
  return regionStatusLine({ ...BASE, ...overrides }, locale, t, pending)
}

function optionIds(selected: string): string[] {
  const status = srnRegionStatus({ selected, regions: [CN, JP, EU] })
  return regionOptions(status).map((r) => r.id)
}

describe("region-text", () => {
  it("names a region in the app's language, else in English", () => {
    expect(regionName(JP, "zh-CN")).toBe("日本")
    expect(regionName(JP, "ja")).toBe("Japan")
    const blank = srnRegion({ names: { de: " " } })
    expect(regionName(blank, "de")).toBe("Mainland China")

    const status = srnRegionStatus({ selected: "jp", regions: [CN, JP] })
    expect(selectedRegionName(status, "zh-CN")).toBe("日本")
    expect(selectedRegionName(srnRegionStatus(), "en")).toBe(null)
    const gone = srnRegionStatus({ selected: "gone" })
    expect(selectedRegionName(gone, "en")).toBe(null)
  })

  it("says the latency, unreachable, or nothing before measuring", () => {
    expect(regionLatencyText(JP, t)).toBe('relay.region.rtt:{"ms":82}')
    const down = { ...US, reachable: false }
    expect(regionLatencyText(down, t)).toBe("relay.region.unreachable")
    expect(regionLatencyText(US, t)).toBe(null)
  })

  it("offers retired regions only while they are the selected one", () => {
    expect(optionIds("cn")).toEqual(["cn", "jp"])
    expect(optionIds("eu")).toEqual(["cn", "jp", "eu"])
  })

  it("suggests the reachable, not retiring region with the lowest latency", () => {
    const fast = { ...CN, reachable: true, rttMs: 35 }
    const retiring = { ...EU, reachable: true, rttMs: 10 }
    const unmeasured = { ...US, rttMs: 5, reachable: null }
    expect(fastestRegion([JP, fast, retiring, unmeasured])).toBe("cn")
    const down = { ...JP, reachable: false, rttMs: null }
    expect(fastestRegion([US, down])).toBe(null)
    // A tie goes to the first in config order.
    expect(fastestRegion([{ ...JP, rttMs: 35 }, fast])).toBe("jp")
  })

  it("recognizes the error of turning SpaceRing on before a region", () => {
    const unset = { code: "c", message: "m", detail: "srn_region_unset" }
    expect(isRegionUnsetError(unset)).toBe(true)
    expect(isRegionUnsetError(new Error("srn_region_unset"))).toBe(false)
  })

  describe("status line", () => {
    const failed = { from: "cn", to: "jp", ok: false, at: 1 }

    it("is empty when all is well", () => {
      expect(line({})).toBe(null)
      expect(line({ lastSwitch: { ...failed, ok: true } })).toBe(null)
    })

    it("shows a switch under way, also one only asked for here", () => {
      expect(line({ switching: { to: "jp" } })).toEqual({
        kind: "switching",
        tone: "busy",
        text: 'relay.region.status.switching:{"name":"Japan"}',
      })
      expect(line({}, "zh-CN", "jp")?.text).toBe(
        'relay.region.status.switching:{"name":"日本"}'
      )
    })

    it("shows a failed switch with the region still in use", () => {
      expect(line({ lastSwitch: failed })).toEqual({
        kind: "switchFailed",
        tone: "error",
        text: 'relay.region.status.switchFailed:{"name":"Mainland China"}',
      })
      expect(
        line({ selected: null, lastSwitch: { ...failed, from: null } })?.text
      ).toBe('relay.region.status.switchFailedTo:{"name":"Japan"}')
    })

    it("forgets a failed switch once another region is selected", () => {
      // Chosen while offline: no switch is recorded.
      expect(line({ selected: "us", lastSwitch: failed })).toBe(null)
      expect(line({ selected: "jp", lastSwitch: failed })).toBe(null)
    })

    it("asks for another region when the selected one retires", () => {
      expect(line({ selected: "eu", selectedState: "retired" })).toEqual({
        kind: "retired",
        tone: "warn",
        text: 'relay.region.status.retired:{"name":"Europe"}',
      })
    })

    it("asks for another region when the selected one is gone", () => {
      expect(line({ selected: "xx", selectedState: "missing" })).toEqual({
        kind: "missing",
        tone: "error",
        text: "relay.region.status.missing",
      })
    })

    it("says the saved list is in use when a refresh failed", () => {
      expect(line({ refreshError: "timeout" })).toEqual({
        kind: "refreshFailed",
        tone: "warn",
        text: "relay.region.status.refreshFailed",
      })
    })

    it("shows one line at a time, the most pressing", () => {
      const all: Partial<RelaySrnRegionStatus> = {
        selectedState: "missing",
        refreshError: "timeout",
        lastSwitch: failed,
      }
      expect(line(all)?.kind).toBe("missing")
      expect(line({ ...all, switching: { to: "jp" } })?.kind).toBe("switching")
      const failedOnRetired: Partial<RelaySrnRegionStatus> = {
        ...all,
        selected: "eu",
        selectedState: "retired",
        lastSwitch: { ...failed, from: "eu" },
      }
      expect(line(failedOnRetired)?.kind).toBe("switchFailed")
      expect(line({ ...failedOnRetired, lastSwitch: null })?.kind).toBe(
        "retired"
      )
      const onlyRefresh: Partial<RelaySrnRegionStatus> = {
        ...all,
        lastSwitch: null,
        selectedState: "ok",
      }
      expect(line(onlyRefresh)?.kind).toBe("refreshFailed")
    })
  })
})
