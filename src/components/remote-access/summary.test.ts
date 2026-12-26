import { describe, expect, it } from "vitest"

import type { RelayLinkStatus, RelayStatus } from "@/lib/remote-access/types"
import { srnRegionStatus } from "@/lib/remote-access/testing"

import {
  isLoopbackAddress,
  linkTone,
  preferredAddress,
  relayProblem,
  summarizeRemoteAccess,
  type DirectAccessState,
} from "./summary"

function link(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return {
    id: "own-1",
    kind: "own",
    name: "Home relay",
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

function srnLink(overrides: Partial<RelayLinkStatus> = {}): RelayLinkStatus {
  return link({ id: "srn", kind: "srn", name: "SpaceRing", ...overrides })
}

function relay(overrides: Partial<RelayStatus> = {}): RelayStatus {
  return {
    enabled: true,
    hostId: "h1",
    srn: { signedIn: true, needsScope: false, displayName: "me" },
    links: [srnLink({ enabled: false, state: "off" })],
    maxOwnRelays: 5,
    useProxy: true,
    clockSkewSecs: null,
    onlineDevices: 0,
    pairing: null,
    srnRegion: srnRegionStatus(),
    ...overrides,
  }
}

const OFF: DirectAccessState = { kind: "off" }
const RUNNING: DirectAccessState = {
  kind: "running",
  bindHost: "0.0.0.0",
  port: 3080,
}

describe("summarizeRemoteAccess", () => {
  it("is idle with both methods off", () => {
    const s = summarizeRemoteAccess({
      direct: OFF,
      relay: relay({ enabled: false }),
      directClients: 0,
    })
    expect(s.tone).toBe("idle")
    expect(s.devices).toBe(0)
  })

  it("is idle while relay status is unknown and direct access is off", () => {
    const s = summarizeRemoteAccess({
      direct: OFF,
      relay: undefined,
      directClients: undefined,
    })
    expect(s.tone).toBe("idle")
  })

  it("is online with direct access running", () => {
    const s = summarizeRemoteAccess({
      direct: RUNNING,
      relay: relay({ enabled: false }),
      directClients: 2,
    })
    expect(s.tone).toBe("online")
    expect(s.devices).toBe(2)
  })

  it("is online on codeg-server, which is direct access itself", () => {
    const s = summarizeRemoteAccess({
      direct: { kind: "server" },
      relay: null,
      directClients: 1,
    })
    expect(s.tone).toBe("online")
    expect(s.devices).toBe(1)
  })

  it("is online with a relay online, and counts its devices", () => {
    const s = summarizeRemoteAccess({
      direct: OFF,
      relay: relay({ links: [link()], onlineDevices: 3 }),
      directClients: 5,
    })
    expect(s.tone).toBe("online")
    // Direct-access browsers count only while direct access is up.
    expect(s.devices).toBe(3)
  })

  it("adds relay devices and direct-access browsers", () => {
    const s = summarizeRemoteAccess({
      direct: RUNNING,
      relay: relay({ links: [link()], onlineDevices: 1 }),
      directClients: 2,
    })
    expect(s.devices).toBe(3)
  })

  it("ignores relay devices while relay access is off", () => {
    const s = summarizeRemoteAccess({
      direct: OFF,
      relay: relay({ enabled: false, onlineDevices: 4 }),
      directClients: 0,
    })
    expect(s.devices).toBe(0)
  })

  it("turns yellow when direct access cannot get its port", () => {
    const s = summarizeRemoteAccess({
      direct: { kind: "problem", reason: "port_in_use", port: 3080 },
      relay: relay({ links: [link()] }),
      directClients: 0,
    })
    expect(s.tone).toBe("warning")
    expect(s.directProblem).toBe(true)
  })

  /** Yellow wins over green: one method working must not hide that the
   *  other needs the person. */
  it("turns yellow when SpaceRing needs a sign-in, even with another relay up", () => {
    const s = summarizeRemoteAccess({
      direct: RUNNING,
      relay: relay({
        srn: { signedIn: false, needsScope: false, displayName: null },
        links: [srnLink({ state: "error" }), link()],
      }),
      directClients: 0,
    })
    expect(s.tone).toBe("warning")
    expect(s.relayProblem).toBe("srn_sign_in")
  })
})

describe("relayProblem", () => {
  it("is none while relay access is off", () => {
    const status = relay({ enabled: false, links: [srnLink()] })
    expect(relayProblem(status)).toBeNull()
  })

  it("asks to re-authorize a login without the relay scope", () => {
    const status = relay({
      srn: { signedIn: true, needsScope: true, displayName: "me" },
      links: [srnLink({ state: "error" })],
    })
    expect(relayProblem(status)).toBe("srn_scope")
  })

  it("names a rejected access key", () => {
    const rejected = link({
      state: "error",
      error: { code: "key_rejected", message: "" },
    })
    expect(relayProblem(relay({ links: [rejected] }))).toBe("key_rejected")
  })

  it("says no relay when none is switched on", () => {
    expect(relayProblem(relay())).toBe("no_relay")
  })

  it("says no relay when every relay keeps failing to connect", () => {
    const retrying = link({
      state: "connecting",
      error: { code: "unreachable", message: "dns" },
    })
    expect(relayProblem(relay({ links: [retrying] }))).toBe("no_relay")
  })

  it("is patient with a relay still making its first connection", () => {
    const status = relay({ links: [link({ state: "connecting" })] })
    expect(relayProblem(status)).toBeNull()
  })
})

describe("linkTone", () => {
  const account = relay()

  it("colours each state", () => {
    expect(linkTone(link(), account)).toBe("ok")
    expect(linkTone(link({ state: "connecting" }), account)).toBe("busy")
    expect(linkTone(link({ enabled: false }), account)).toBe("off")
    const rejected = link({
      state: "error",
      error: { code: "key_rejected", message: "" },
    })
    expect(linkTone(rejected, account)).toBe("error")
  })

  it("is yellow for a SpaceRing relay waiting on the account", () => {
    const signedOut = relay({
      srn: { signedIn: false, needsScope: false, displayName: null },
    })
    expect(linkTone(srnLink({ state: "error" }), signedOut)).toBe("warn")
  })
})

describe("addresses", () => {
  it("tells loopback addresses apart", () => {
    expect(isLoopbackAddress("http://127.0.0.1:3080")).toBe(true)
    expect(isLoopbackAddress("127.0.0.1")).toBe(true)
    expect(isLoopbackAddress("http://localhost:3080")).toBe(true)
    expect(isLoopbackAddress("http://[::1]:3080")).toBe(true)
    expect(isLoopbackAddress("http://192.168.1.5:3080")).toBe(false)
    expect(isLoopbackAddress("0.0.0.0")).toBe(false)
  })

  it("prefers an address other devices can open", () => {
    const local = "http://127.0.0.1:3080"
    const lan = "http://192.168.1.5:3080"
    expect(preferredAddress([local, lan])).toBe(lan)
    expect(preferredAddress([local])).toBe(local)
    expect(preferredAddress([])).toBeNull()
  })
})
