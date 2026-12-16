import { describe, expect, it } from "vitest"

import type {
  RelayDevice,
  RelayLinkStatus,
  RelayStatus,
} from "@/lib/remote-access/types"
import { srnRegionStatus } from "@/lib/remote-access/testing"

import {
  deviceKind,
  deviceQuotaNote,
  linkStateText,
  linkTone,
  onlineRelayLinks,
  ownRelayProblemOf,
  relayCommandErrorMessage,
  hostOf,
  srnAccountText,
  srnIssueOf,
} from "./relay-text"

const t = (key: string, values?: Record<string, string | number>) =>
  values ? `${key}:${JSON.stringify(values)}` : key

function link(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return {
    id: "own-1",
    kind: "own",
    name: "Home",
    url: "https://relay.example.com",
    enabled: true,
    state: "online",
    error: null,
    limits: null,
    tier: null,
    region: null,
    shell: true,
    ...overrides,
  }
}

function status(links: RelayLinkStatus[], enabled = true): RelayStatus {
  return {
    enabled,
    hostId: "h",
    srn: { signedIn: true, needsScope: false, displayName: null },
    links,
    maxOwnRelays: 5,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus(),
  }
}

describe("relay-text", () => {
  it("reads a known problem from the command error's detail only", () => {
    const known = { code: "invalid_input", message: "x", detail: "duplicate" }
    const unknown = { code: "invalid_input", message: "x", detail: "nope" }
    expect(ownRelayProblemOf(known)).toBe("duplicate")
    expect(ownRelayProblemOf(unknown)).toBe(null)
    expect(ownRelayProblemOf(new Error("duplicate"))).toBe(null)
  })

  it("translates a relay error code, and passes anything else through", () => {
    const limit = { code: "c", message: "m", detail: "srn_host_limit" }
    expect(relayCommandErrorMessage(limit, t)).toBe(
      "relay.linkError.srn_host_limit"
    )
    const other = relayCommandErrorMessage(new Error("boom"), t)
    expect(other).toBe('errors.generic:{"message":"boom"}')
  })

  it("tones and words a link by its state", () => {
    expect(linkTone(link({ enabled: false }))).toBe("off")
    expect(linkTone(link({ state: "connecting" }))).toBe("busy")
    const signedOut = link({
      state: "error",
      error: { code: "srn_signed_out", message: "" },
    })
    expect(linkTone(signedOut)).toBe("warn")
    expect(linkStateText(signedOut, t)).toBe("relay.linkError.srn_signed_out")
    const rejected = link({
      state: "error",
      error: { code: "key_rejected", message: "" },
    })
    expect(linkTone(rejected)).toBe("error")
    // Retrying after a failure says why, not just "connecting".
    const retrying = link({
      state: "connecting",
      error: { code: "unreachable", message: "" },
    })
    expect(linkStateText(retrying, t)).toBe("relay.linkError.unreachable")
  })

  it("counts only links that are on and online, and none with relay off", () => {
    const links = [
      link(),
      link({ id: "own-2", state: "connecting" }),
      link({ id: "own-3", enabled: false }),
    ]
    expect(onlineRelayLinks(status(links)).map((l) => l.id)).toEqual(["own-1"])
    expect(onlineRelayLinks(status(links, false))).toEqual([])
  })

  it("names the relays a device over a quota can still use", () => {
    const device: RelayDevice = {
      id: 1,
      name: "Phone",
      userAgent: "Mozilla/5.0 (Linux; Android 14) Mobile",
      pairedAt: 0,
      lastSeenAt: null,
      online: false,
      viaRelayId: null,
      lastRelayId: null,
      excludedFrom: [{ relayId: "srn", reason: "over_limit" }],
      push: false,
    }
    const srn = link({ id: "srn", kind: "srn", name: "SpaceRing" })
    expect(deviceQuotaNote(device, status([srn, link()]), t)).toBe(
      'devices.paired.onlyVia:{"relays":"Home","excluded":"relay.hosted.shortName"}'
    )
    expect(deviceQuotaNote(device, status([srn]), t)).toBe(
      'devices.paired.noRelayRoom:{"excluded":"relay.hosted.shortName"}'
    )
    const unlimited = { ...device, excludedFrom: [] }
    expect(deviceQuotaNote(unlimited, status([]), t)).toBe(null)
    expect(deviceKind(device.userAgent)).toBe("phone")
    expect(deviceKind("Mozilla/5.0 (Windows NT 10.0)")).toBe("computer")
  })

  it("words the account with the parts it has", () => {
    expect(srnAccountText(status([]), link(), t)).toBe(null)
    const free = link({
      kind: "srn",
      tier: "free",
      limits: { hosts: 2, devices: 4, conns: 8, bps: 0 },
    })
    const named = {
      ...status([free]),
      srn: { signedIn: true, needsScope: false, displayName: "xggz" },
    }
    expect(srnAccountText(named, free, t)).toBe(
      'xggz · relay.hosted.tierFree · relay.hosted.limits:{"hosts":2,"devices":4}'
    )
  })

  it("puts first what stops SpaceRing until the user acts", () => {
    const srn = (overrides: Partial<RelayLinkStatus> = {}) =>
      link({ id: "srn", kind: "srn", name: "SpaceRing", ...overrides })
    const off = status([srn({ enabled: false })])
    expect(srnIssueOf({ ...off, srn: { ...off.srn, signedIn: false } })).toBe(
      null
    )
    const on = status([srn()])
    expect(srnIssueOf(on)).toBe(null)
    expect(srnIssueOf({ ...on, srn: { ...on.srn, signedIn: false } })).toEqual({
      kind: "signIn",
    })
    expect(srnIssueOf({ ...on, srn: { ...on.srn, needsScope: true } })).toEqual(
      { kind: "scope" }
    )
    expect(
      srnIssueOf({
        ...on,
        srnRegion: srnRegionStatus({
          selected: "xx",
          selectedState: "missing",
        }),
      })
    ).toEqual({ kind: "region" })
    const removed = status([
      srn({ state: "error", error: { code: "srn_host_removed", message: "" } }),
    ])
    expect(srnIssueOf(removed)).toEqual({
      kind: "stopped",
      code: "srn_host_removed",
    })
    // Still retrying: not the user's to fix.
    const retrying = status([
      srn({ state: "connecting", error: { code: "unreachable", message: "" } }),
    ])
    expect(srnIssueOf(retrying)).toBe(null)
  })

  it("shows an address by its host", () => {
    expect(hostOf("https://relay.example.com")).toBe("relay.example.com")
    expect(hostOf("http://192.168.1.10:3080")).toBe("192.168.1.10:3080")
    expect(hostOf("not a url")).toBe("not a url")
  })
})
