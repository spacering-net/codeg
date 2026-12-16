/**
 * What the Device remembers about its pairing: the Host it may resume and
 * its own long-term Noise key.
 *
 * The device key is generated once per Shell origin and reused across
 * pairings (the Host identifies a device by its Noise public key). Its
 * private half is a non-extractable `CryptoKey`, so even script on this
 * origin can use it but never read it.
 */
import {
  exportRawPrivate,
  generateX25519,
  x25519FromPrivate,
  type X25519KeyPair,
} from "../proto/keys.ts"
import { kvBackend } from "./db.ts"

export interface HostRecord {
  hostId: string
  /** b64u of the Host's X25519 public key (the Noise responder static). */
  hostNoisePk: string
  hostName: string
  /** Device tag the Host assigned at approval. */
  tag: string
  /** b64u of the 32-byte device token T. */
  token: string
  relays: { id: string; url: string }[]
  /** Unix milliseconds. */
  pairedAt: number
}

const HOST_KEY = "current"
const DEVICE_KEY = "device"

function isRelayList(value: unknown): value is { id: string; url: string }[] {
  return (
    Array.isArray(value) &&
    value.every(
      (r) =>
        typeof r === "object" &&
        r !== null &&
        typeof (r as { id?: unknown }).id === "string" &&
        typeof (r as { url?: unknown }).url === "string"
    )
  )
}

/** Shape check: a record written by another Shell version must not crash. */
function isHostRecord(value: unknown): value is HostRecord {
  if (typeof value !== "object" || value === null) return false
  const r = value as Record<string, unknown>
  return (
    typeof r.hostId === "string" &&
    typeof r.hostNoisePk === "string" &&
    typeof r.hostName === "string" &&
    typeof r.tag === "string" &&
    typeof r.token === "string" &&
    typeof r.pairedAt === "number" &&
    isRelayList(r.relays)
  )
}

function copyRecord(r: HostRecord): HostRecord {
  return {
    hostId: r.hostId,
    hostNoisePk: r.hostNoisePk,
    hostName: r.hostName,
    tag: r.tag,
    token: r.token,
    relays: r.relays.map((x) => ({ id: x.id, url: x.url })),
    pairedAt: r.pairedAt,
  }
}

export async function loadHost(): Promise<HostRecord | null> {
  const value = await (await kvBackend()).get<unknown>("host", HOST_KEY)
  return isHostRecord(value) ? copyRecord(value) : null
}

export async function saveHost(r: HostRecord): Promise<void> {
  await (await kvBackend()).put("host", HOST_KEY, copyRecord(r))
}

/** A pairing as one tab saw it: the Host and the tag it gave this device. */
export interface PairingRef {
  hostId: string
  tag: string
}

function isPairing(value: HostRecord, pairing: PairingRef | null): boolean {
  return (
    pairing !== null &&
    value.hostId === pairing.hostId &&
    value.tag === pairing.tag
  )
}

/**
 * Stores `r` unless the stored pairing is another computer's that
 * `replaces` does not name (one transaction): another tab may have paired
 * since this one looked. `previous` is what was stored before; when
 * `stored` is false it is the pairing that kept `r` out.
 */
export async function saveHostReplacing(
  r: HostRecord,
  replaces: PairingRef | null
): Promise<{ stored: boolean; previous: HostRecord | null }> {
  let result: { stored: boolean; previous: HostRecord | null } = {
    stored: false,
    previous: null,
  }
  await (
    await kvBackend()
  ).update("host", HOST_KEY, (value) => {
    const previous = isHostRecord(value) ? copyRecord(value) : null
    const stored =
      previous === null ||
      previous.hostId === r.hostId ||
      isPairing(previous, replaces)
    result = { stored, previous }
    return stored ? copyRecord(r) : undefined
  })
  return result
}

/**
 * Drops the Host record; the device key stays for the next pairing. With
 * `pairing`, only while the stored record is still that pairing (one
 * transaction): another tab may have paired again since this one read it.
 * Resolves with whether a record was dropped.
 */
export async function forgetHost(pairing?: PairingRef): Promise<boolean> {
  const kv = await kvBackend()
  if (!pairing) {
    await kv.delete("host", HOST_KEY)
    return true
  }
  let dropped = false
  await kv.update("host", HOST_KEY, (value) => {
    dropped = isHostRecord(value) && isPairing(value, pairing)
    return dropped ? null : undefined
  })
  return dropped
}

/**
 * Changes fields of the stored pairing in one transaction, and only while
 * it is still the pairing `hostId` / `tag` name: another tab may have paired
 * again (or forgotten the Host) since this one read it.
 */
async function patchHost(
  hostId: string,
  tag: string | null,
  patch: Partial<Pick<HostRecord, "hostName" | "relays">>
): Promise<void> {
  await (
    await kvBackend()
  ).update("host", HOST_KEY, (value) => {
    if (!isHostRecord(value) || value.hostId !== hostId) return undefined
    if (tag !== null && value.tag !== tag) return undefined
    return copyRecord({ ...value, ...patch })
  })
}

/**
 * Replaces the stored relay list of `hostId` (CTRL `relays.update`). A no-op
 * when the stored record belongs to another Host or is gone.
 */
export async function updateHostRelays(
  hostId: string,
  relays: { id: string; url: string }[]
): Promise<void> {
  await patchHost(hostId, null, {
    relays: relays.map((x) => ({ id: x.id, url: x.url })),
  })
}

/** Stores the Host's new name, for the pairing `tag` names only. */
export async function updateHostName(
  hostId: string,
  tag: string,
  hostName: string
): Promise<void> {
  await patchHost(hostId, tag, { hostName })
}

/**
 * The device key at rest: the raw private key. Not a `CryptoKey`: WebKit
 * stores an X25519 `CryptoKey` in IndexedDB but cannot read it back, so a
 * Safari device would get a new key (and be unknown to its computer) on
 * every page load. In memory it is imported non-extractable.
 */
interface StoredDeviceKey {
  privateRaw: Uint8Array
}

function isStoredDeviceKey(value: unknown): value is StoredDeviceKey {
  if (typeof value !== "object" || value === null) return false
  const raw = (value as Record<string, unknown>).privateRaw
  return raw instanceof Uint8Array && raw.length === 32
}

let deviceKeyPromise: Promise<X25519KeyPair> | null = null

/**
 * The device's static X25519 key, created on first use. Concurrent callers
 * (and concurrent tabs) end up with the same key.
 */
export function getDeviceKey(): Promise<X25519KeyPair> {
  if (!deviceKeyPromise) {
    deviceKeyPromise = loadOrCreateDeviceKey()
    // A failure (e.g. no X25519 in this browser) must not stick forever.
    deviceKeyPromise.catch(() => {
      deviceKeyPromise = null
    })
  }
  return deviceKeyPromise
}

async function loadOrCreateDeviceKey(): Promise<X25519KeyPair> {
  const kv = await kvBackend()
  const existing = await kv.get<unknown>("keys", DEVICE_KEY)
  if (isStoredDeviceKey(existing)) return x25519FromPrivate(existing.privateRaw)
  const fresh: StoredDeviceKey = {
    privateRaw: await exportRawPrivate((await generateX25519(true)).privateKey),
  }
  let stored: unknown = fresh
  if (existing !== undefined) {
    // Unreadable leftovers: replace them rather than keep failing.
    await kv.put("keys", DEVICE_KEY, fresh)
  } else {
    stored = await kv.putIfAbsent<unknown>("keys", DEVICE_KEY, fresh)
  }
  return x25519FromPrivate(
    isStoredDeviceKey(stored) ? stored.privateRaw : fresh.privateRaw
  )
}

/** Forgets the cached key promise (tests that swap the backend). */
export function resetDeviceKeyCache(): void {
  deviceKeyPromise = null
}
