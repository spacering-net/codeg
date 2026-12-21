/**
 * What the Device remembers about its pairing: the Host it may resume and
 * its own long-term Noise key.
 *
 * The device key belongs to one Host: it is generated the first time this
 * origin pairs with that Host and reused when it pairs with it again (the
 * Host identifies a device by its Noise public key). A self-hosted relay's
 * page keeps one Host at a time; pairing another one there uses a key of
 * its own, so the two computers never see the same device key, and the
 * replaced Host's key is dropped with its pairing.
 *
 * At rest the private key is plain bytes (see `StoredDeviceKey`): script on
 * this origin can read it, as it can read the device token next to it. The
 * exposure is that of a direct-access token kept by a browser: whoever runs
 * script on this origin can act as this device until it is removed on the
 * computer.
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
const HOSTS_KEY = "list"

function isHostRecordList(value: unknown): value is HostRecord[] {
  return Array.isArray(value) && value.every(isHostRecord)
}

function upsertHostInList(list: HostRecord[], r: HostRecord): HostRecord[] {
  const next = copyRecord(r)
  const idx = list.findIndex((item) => item.hostId === next.hostId)
  if (idx === -1) return [...list, next]
  const out = list.map(copyRecord)
  out[idx] = next
  return out
}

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

/**
 * All computers stored at this origin. Falls back to the single legacy
 * `current` record so an existing pairing upgrades without re-pairing.
 */
export async function loadHosts(): Promise<HostRecord[]> {
  const kv = await kvBackend()
  const [rawList, rawCurrent] = await Promise.all([
    kv.get<unknown>("host", HOSTS_KEY),
    kv.get<unknown>("host", HOST_KEY),
  ])
  const list = isHostRecordList(rawList) ? rawList.map(copyRecord) : []
  if (isHostRecord(rawCurrent)) {
    return upsertHostInList(list, rawCurrent)
  }
  return list
}

export async function saveHost(r: HostRecord): Promise<void> {
  const kv = await kvBackend()
  const copy = copyRecord(r)
  await kv.put("host", HOST_KEY, copy)
  await kv.update("host", HOSTS_KEY, (value) => {
    const list = isHostRecordList(value) ? value : []
    return upsertHostInList(list, copy)
  })
}

/**
 * Stores `r` as the active computer while keeping any other paired
 * computers (and their device keys) in the multi-host list.
 */
export async function saveHostKeepOthers(r: HostRecord): Promise<void> {
  const kv = await kvBackend()
  const copy = copyRecord(r)
  const existingCurrent = await kv.get<unknown>("host", HOST_KEY)
  await kv.update("host", HOSTS_KEY, (value) => {
    let list = isHostRecordList(value) ? value.map(copyRecord) : []
    if (isHostRecord(existingCurrent)) {
      list = upsertHostInList(list, existingCurrent)
    }
    return upsertHostInList(list, copy)
  })
  await kv.put("host", HOST_KEY, copy)
}

/**
 * Makes a previously paired computer from the multi-host list the active
 * one. Returns null when `hostId` is not in the list.
 */
export async function selectHost(hostId: string): Promise<HostRecord | null> {
  const list = await loadHosts()
  const target = list.find((item) => item.hostId === hostId)
  if (!target) return null
  await (await kvBackend()).put("host", HOST_KEY, copyRecord(target))
  return copyRecord(target)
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
  if (result.stored) {
    await (await kvBackend()).put("host", HOSTS_KEY, [copyRecord(r)])
  }
  return result
}

/**
 * Drops the Host record; its device key stays, should the same Host be
 * paired again (`pair()` drops it when another Host's pairing replaces
 * this one). With
 * `pairing`, only while the stored record is still that pairing (one
 * transaction): another tab may have paired again since this one read it.
 * Resolves with whether a record was dropped.
 */
export async function forgetHost(pairing?: PairingRef): Promise<boolean> {
  const kv = await kvBackend()
  if (!pairing) {
    await kv.delete("host", HOST_KEY)
    await kv.delete("host", HOSTS_KEY)
    return true
  }
  let droppedFromList = false
  let remaining: HostRecord[] = []
  await kv.update("host", HOSTS_KEY, (value) => {
    if (!isHostRecordList(value)) return undefined
    const next = value.filter((item) => !isPairing(item, pairing))
    droppedFromList = next.length !== value.length
    remaining = next.map(copyRecord)
    if (!droppedFromList) return undefined
    return remaining.length > 0 ? remaining : null
  })
  let droppedCurrent = false
  await kv.update("host", HOST_KEY, (value) => {
    if (!isHostRecord(value) || !isPairing(value, pairing)) return undefined
    droppedCurrent = true
    return remaining.length > 0 ? copyRecord(remaining[0]) : null
  })
  return droppedCurrent || droppedFromList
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
  const kv = await kvBackend()
  await kv.update("host", HOST_KEY, (value) => {
    if (!isHostRecord(value) || value.hostId !== hostId) return undefined
    if (tag !== null && value.tag !== tag) return undefined
    return copyRecord({ ...value, ...patch })
  })
  await kv.update("host", HOSTS_KEY, (value) => {
    if (!isHostRecordList(value)) return undefined
    let changed = false
    const next = value.map((item) => {
      if (item.hostId !== hostId) return item
      if (tag !== null && item.tag !== tag) return item
      changed = true
      return copyRecord({ ...item, ...patch })
    })
    return changed ? next : undefined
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
 * The device key at rest: the raw private key, readable by any script on
 * this origin. Not a `CryptoKey`: WebKit stores an X25519 `CryptoKey` in
 * IndexedDB but cannot read it back, so a Safari device would get a new key
 * (and be unknown to its computer) on every page load. In memory it is
 * imported non-extractable.
 */
interface StoredDeviceKey {
  privateRaw: Uint8Array
}

/** The `keys` entry of the device key for `hostId`. */
function deviceKeyName(hostId: string): string {
  return `device:${hostId}`
}

function isStoredDeviceKey(value: unknown): value is StoredDeviceKey {
  if (typeof value !== "object" || value === null) return false
  const raw = (value as Record<string, unknown>).privateRaw
  return raw instanceof Uint8Array && raw.length === 32
}

const deviceKeyPromises = new Map<string, Promise<X25519KeyPair>>()

/**
 * This device's static X25519 key for `hostId`, created on first use.
 * Concurrent callers (and concurrent tabs) end up with the same key.
 */
export function getDeviceKey(hostId: string): Promise<X25519KeyPair> {
  let promise = deviceKeyPromises.get(hostId)
  if (!promise) {
    const loading = loadOrCreateDeviceKey(deviceKeyName(hostId))
    deviceKeyPromises.set(hostId, loading)
    // A failure (e.g. no X25519 in this browser) must not stick forever.
    loading.catch(() => {
      if (deviceKeyPromises.get(hostId) === loading) {
        deviceKeyPromises.delete(hostId)
      }
    })
    promise = loading
  }
  return promise
}

async function loadOrCreateDeviceKey(name: string): Promise<X25519KeyPair> {
  const kv = await kvBackend()
  const existing = await kv.get<unknown>("keys", name)
  if (isStoredDeviceKey(existing)) return x25519FromPrivate(existing.privateRaw)
  const fresh: StoredDeviceKey = {
    privateRaw: await exportRawPrivate((await generateX25519(true)).privateKey),
  }
  let stored: unknown = fresh
  if (existing !== undefined) {
    // Unreadable leftovers: replace them rather than keep failing.
    await kv.put("keys", name, fresh)
  } else {
    stored = await kv.putIfAbsent<unknown>("keys", name, fresh)
  }
  return x25519FromPrivate(
    isStoredDeviceKey(stored) ? stored.privateRaw : fresh.privateRaw
  )
}

/**
 * Drops the device key for `hostId`: its pairing was replaced by another
 * Host's, and pairing that Host again later is a new device anyway.
 */
export async function forgetDeviceKey(hostId: string): Promise<void> {
  deviceKeyPromises.delete(hostId)
  await (await kvBackend()).delete("keys", deviceKeyName(hostId))
}

/** Forgets the cached key promises (tests that swap the backend). */
export function resetDeviceKeyCache(): void {
  deviceKeyPromises.clear()
}
