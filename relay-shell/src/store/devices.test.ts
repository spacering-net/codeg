// @vitest-environment node

import { afterEach, beforeEach, describe, expect, it } from "vitest"

import { createMemoryBackend, isStoragePersistent, setKvBackend } from "./db.ts"
import {
  forgetDeviceKey,
  forgetHost,
  getDeviceKey,
  loadHost,
  loadHosts,
  resetDeviceKeyCache,
  saveHost,
  saveHostKeepOthers,
  saveHostReplacing,
  selectHost,
  updateHostName,
  updateHostRelays,
  type HostRecord,
} from "./devices.ts"
import {
  currentUserAgent,
  defaultDeviceName,
  loadDeviceName,
  normalizeDeviceName,
  saveDeviceName,
} from "./meta.ts"

const RECORD: HostRecord = {
  hostId: "fvyrmqvxe2yeialcpsu7xlbs6u",
  hostNoisePk: "pk",
  hostName: "Studio",
  tag: "tag-1",
  token: "token",
  relays: [{ id: "srn", url: "https://relay-a.example" }],
  pairedAt: 1_700_000_000_000,
}

beforeEach(() => {
  setKvBackend(createMemoryBackend())
  resetDeviceKeyCache()
})

afterEach(() => {
  setKvBackend(null)
  resetDeviceKeyCache()
})

describe("host record", () => {
  it("saves, loads and forgets", async () => {
    expect(await loadHost()).toBeNull()
    await saveHost(RECORD)
    expect(await loadHost()).toEqual(RECORD)
    await forgetHost()
    expect(await loadHost()).toBeNull()
  })

  it("ignores a malformed stored value", async () => {
    const kv = createMemoryBackend()
    setKvBackend(kv)
    await kv.put("host", "current", { hostId: 1, relays: "nope" })
    expect(await loadHost()).toBeNull()
  })

  it("updates the relay list only for the stored host", async () => {
    await saveHost(RECORD)
    const relays = [{ id: "own-1", url: "https://relay-b.example" }]
    await updateHostRelays("aaaaaaaaaaaaaaaaaaaaaaaaaa", relays)
    expect((await loadHost())?.relays).toEqual(RECORD.relays)
    await updateHostRelays(RECORD.hostId, relays)
    expect(await loadHost()).toEqual({ ...RECORD, relays })
  })

  it("forgets a given pairing only while it is the stored one", async () => {
    const repaired = { ...RECORD, tag: "tag-2" }
    await saveHost(repaired)
    // A tab still holding the old pairing forgets it late.
    await forgetHost({ hostId: RECORD.hostId, tag: RECORD.tag })
    expect(await loadHost()).toEqual(repaired)
    await forgetHost({ hostId: "aaaaaaaaaaaaaaaaaaaaaaaaaa", tag: "tag-2" })
    expect(await loadHost()).toEqual(repaired)
    expect(await forgetHost({ hostId: RECORD.hostId, tag: "tag-2" })).toBe(true)
    expect(await loadHost()).toBeNull()
    expect(await forgetHost({ hostId: RECORD.hostId, tag: "tag-2" })).toBe(
      false
    )
  })

  it("replaces another computer's pairing only when it was named", async () => {
    const other = { ...RECORD, hostId: "aaaaaaaaaaaaaaaaaaaaaaaaaa" }
    expect(await saveHostReplacing(RECORD, null)).toEqual({
      stored: true,
      previous: null,
    })
    // Another tab paired a different computer since this one looked.
    expect(await saveHostReplacing(other, null)).toEqual({
      stored: false,
      previous: RECORD,
    })
    expect(
      await saveHostReplacing(other, { hostId: RECORD.hostId, tag: "tag-2" })
    ).toMatchObject({ stored: false })
    expect(await loadHost()).toEqual(RECORD)
    expect(
      await saveHostReplacing(other, { hostId: RECORD.hostId, tag: RECORD.tag })
    ).toEqual({ stored: true, previous: RECORD })
    expect(await loadHost()).toEqual(other)
    // The same computer paired again needs no consent.
    const repaired = { ...other, tag: "tag-2" }
    expect(await saveHostReplacing(repaired, null)).toMatchObject({
      stored: true,
    })
    expect(await loadHost()).toEqual(repaired)
  })
})

describe("host name update", () => {
  it("renames the pairing it was read from", async () => {
    await saveHost(RECORD)
    await updateHostName(RECORD.hostId, RECORD.tag, "Studio 2")
    expect((await loadHost())?.hostName).toBe("Studio 2")
  })

  it("leaves a newer pairing or a forgotten Host alone", async () => {
    const repaired = { ...RECORD, tag: "tag-2", hostName: "Studio" }
    await saveHost(repaired)
    // A tab that resumed the old pairing reports a rename late.
    await updateHostName(RECORD.hostId, RECORD.tag, "Old name")
    expect(await loadHost()).toEqual(repaired)
    await forgetHost()
    await updateHostName(RECORD.hostId, "tag-2", "Gone")
    expect(await loadHost()).toBeNull()
  })
})

describe("device key", () => {
  const HOST = RECORD.hostId
  const OTHER_HOST = "aaaaaaaaaaaaaaaaaaaaaaaaaa"
  const NAME = `device:${HOST}`

  it("is created once, non-extractable, and kept across pairings", async () => {
    const first = await getDeviceKey(HOST)
    expect(first.publicKey).toHaveLength(32)
    expect(first.privateKey.extractable).toBe(false)
    await saveHost(RECORD)
    await forgetHost()
    resetDeviceKeyCache()
    const again = await getDeviceKey(HOST)
    expect(again.publicKey).toEqual(first.publicKey)
  })

  it("gives concurrent callers the same key", async () => {
    const [a, b] = await Promise.all([getDeviceKey(HOST), getDeviceKey(HOST)])
    expect(a).toBe(b)
  })

  it("is another key for another computer", async () => {
    const a = await getDeviceKey(HOST)
    const b = await getDeviceKey(OTHER_HOST)
    expect(b.publicKey).not.toEqual(a.publicKey)
    resetDeviceKeyCache()
    expect((await getDeviceKey(HOST)).publicKey).toEqual(a.publicKey)
  })

  it("is made anew once forgotten", async () => {
    const kv = createMemoryBackend()
    setKvBackend(kv)
    const a = await getDeviceKey(HOST)
    const b = await getDeviceKey(OTHER_HOST)
    await forgetDeviceKey(HOST)
    expect(await kv.get("keys", NAME)).toBeUndefined()
    expect((await getDeviceKey(HOST)).publicKey).not.toEqual(a.publicKey)
    // The other computer's key stays.
    resetDeviceKeyCache()
    expect((await getDeviceKey(OTHER_HOST)).publicKey).toEqual(b.publicKey)
  })

  it("replaces an unreadable stored key", async () => {
    const kv = createMemoryBackend()
    setKvBackend(kv)
    await kv.put("keys", NAME, { privateKey: "x", publicKey: [] })
    const key = await getDeviceKey(HOST)
    expect(key.publicKey).toHaveLength(32)
    const stored = await kv.get<{ privateRaw: Uint8Array }>("keys", NAME)
    expect(stored?.privateRaw).toHaveLength(32)
    resetDeviceKeyCache()
    expect((await getDeviceKey(HOST)).publicKey).toEqual(key.publicKey)
  })

  it("is kept as raw bytes, not a CryptoKey (WebKit cannot read one back)", async () => {
    const kv = createMemoryBackend()
    setKvBackend(kv)
    const key = await getDeviceKey(HOST)
    const stored = await kv.get<Record<string, unknown>>("keys", NAME)
    expect(Object.keys(stored ?? {})).toEqual(["privateRaw"])
    expect(stored?.privateRaw).toBeInstanceOf(Uint8Array)
    // A key object left by an earlier Shell is replaced, not trusted.
    await kv.put("keys", NAME, {
      privateKey: key.privateKey,
      publicKey: key.publicKey,
    })
    resetDeviceKeyCache()
    const next = await getDeviceKey(HOST)
    expect(next.publicKey).toHaveLength(32)
    expect(
      (await kv.get<Record<string, unknown>>("keys", NAME))?.privateRaw
    ).toBeInstanceOf(Uint8Array)
  })
})

describe("storage", () => {
  it("falls back to memory without IndexedDB", async () => {
    setKvBackend(null)
    expect(await isStoragePersistent()).toBe(false)
  })
})

describe("device name", () => {
  it.each([
    [
      "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
      "Safari on iPhone",
    ],
    [
      "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
      "Chrome on Mac",
    ],
    [
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0",
      "Firefox on Windows",
    ],
    [
      "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36 EdgA/131.0.0.0",
      "Edge on Android",
    ],
    ["", "Browser"],
  ])("names %j as %s", (ua, name) => {
    expect(defaultDeviceName(ua)).toBe(name)
  })

  it("stores a trimmed name and falls back to the default", async () => {
    await saveDeviceName("  My phone  ")
    expect(await loadDeviceName()).toBe("My phone")
    await saveDeviceName("   ")
    expect(await loadDeviceName()).toBe(defaultDeviceName(currentUserAgent()))
    expect(normalizeDeviceName("x".repeat(100))).toHaveLength(64)
  })
})

describe("multi-host storage", () => {
  it("keeps multiple hosts, selects between them, and falls back on forget", async () => {
    const firstId = "aaaaaaaaaaaaaaaaaaaaaaaaaa"
    const secondId = "bbbbbbbbbbbbbbbbbbbbbbbbbb"
    const first: HostRecord = {
      hostId: firstId,
      hostNoisePk: "pk-1",
      hostName: "MacBook Pro",
      tag: "t1",
      token: "tok-1",
      relays: [{ id: "r1", url: "https://relay.example" }],
      pairedAt: 1_000,
    }
    const second: HostRecord = {
      hostId: secondId,
      hostNoisePk: "pk-2",
      hostName: "Mac Studio",
      tag: "t2",
      token: "tok-2",
      relays: [{ id: "r1", url: "https://relay.example" }],
      pairedAt: 2_000,
    }
    await saveHost(first)
    await saveHostKeepOthers(second)

    const hosts = await loadHosts()
    expect(hosts.map((h) => h.hostId)).toEqual([firstId, secondId])
    expect((await loadHost())?.hostId).toBe(secondId)

    const picked = await selectHost(firstId)
    expect(picked?.hostName).toBe("MacBook Pro")
    expect((await loadHost())?.hostId).toBe(firstId)

    await updateHostName(firstId, "t1", "MBP Renamed")
    expect(
      (await loadHosts()).find((h) => h.hostId === firstId)?.hostName
    ).toBe("MBP Renamed")

    expect(await forgetHost({ hostId: firstId, tag: "t1" })).toBe(true)
    expect((await loadHosts()).map((h) => h.hostId)).toEqual([secondId])
    expect((await loadHost())?.hostId).toBe(secondId)
  })
})
