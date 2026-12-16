/**
 * What the Device remembers about its pairing: the Host it may resume and
 * its own long-term Noise key.
 *
 * The device key is generated once per Shell origin and reused across
 * pairings (the Host identifies a device by its Noise public key). Its
 * private half is a non-extractable `CryptoKey`, so even script on this
 * origin can use it but never read it.
 */
import { generateX25519, type X25519KeyPair } from "../proto/keys.ts"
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

/**
 * Drops the Host record; the device key stays for the next pairing. With
 * `pairing`, only while the stored record is still that pairing (one
 * transaction): another tab may have paired again since this one read it.
 */
export async function forgetHost(pairing?: {
  hostId: string
  tag: string
}): Promise<void> {
  const kv = await kvBackend()
  if (!pairing) {
    await kv.delete("host", HOST_KEY)
    return
  }
  await kv.update("host", HOST_KEY, (value) =>
    isHostRecord(value) &&
    value.hostId === pairing.hostId &&
    value.tag === pairing.tag
      ? null
      : undefined
  )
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

interface StoredDeviceKey {
  privateKey: CryptoKey
  publicKey: Uint8Array
}

function isStoredDeviceKey(value: unknown): value is StoredDeviceKey {
  if (typeof value !== "object" || value === null) return false
  const k = value as Record<string, unknown>
  return (
    typeof CryptoKey !== "undefined" &&
    k.privateKey instanceof CryptoKey &&
    k.publicKey instanceof Uint8Array &&
    k.publicKey.length === 32
  )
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
  if (isStoredDeviceKey(existing)) return existing
  const fresh = await generateX25519(false)
  if (existing !== undefined) {
    // Unreadable leftovers: replace them rather than keep failing.
    await kv.put("keys", DEVICE_KEY, fresh)
    return fresh
  }
  const stored = await kv.putIfAbsent<unknown>("keys", DEVICE_KEY, fresh)
  return isStoredDeviceKey(stored) ? stored : fresh
}

/** Forgets the cached key promise (tests that swap the backend). */
export function resetDeviceKeyCache(): void {
  deviceKeyPromise = null
}
