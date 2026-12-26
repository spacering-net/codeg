// Remote access: the "Relay access" half of the Remote access settings page,
// the status-bar entry and the approval dialog. Mirrors the Rust DTOs in
// `src-tauri/src/relay/dto.rs` (serde camelCase). "Direct access" (the old
// web service) keeps its own API in `@/lib/api` (`getWebServerStatus`, …).

/** Limits a relay applies to this Host (`bps` 0 = unlimited). */
export interface RelayLimits {
  hosts: number
  devices: number
  conns: number
  bps: number
}

export type RelayKind = "srn" | "own"

/** `off`: disabled (or relay access as a whole is off). `connecting`:
 *  dialing or logging in (also between retries). `online`: logged in.
 *  `error`: stopped until the user acts (see `error.code`). `draining`: the
 *  relay announced shutdown; reconnecting elsewhere. */
export type RelayLinkState =
  | "off"
  | "connecting"
  | "online"
  | "error"
  | "draining"

/** Why a link is in `error` (or why the last attempt failed while it keeps
 *  retrying in `connecting`). */
export type RelayErrorCode =
  /** SpaceRing: not signed in. */
  | "srn_signed_out"
  /** SpaceRing: signed in, but the login lacks the `relay:host` scope. */
  | "srn_needs_scope"
  /** SpaceRing: this computer was removed in the SpaceRing console. */
  | "srn_host_removed"
  /** SpaceRing: the account's host quota is used up. */
  | "srn_host_limit"
  /** SpaceRing: this computer is registered to another SpaceRing account. */
  | "srn_host_taken"
  /** Self-hosted: the relay rejected the access key. */
  | "key_rejected"
  /** The relay is not a codeg-relay or speaks another protocol version. */
  | "not_a_relay"
  /** TLS, DNS or connect failure (still retrying). */
  | "unreachable"
  /**
   * This computer's relay identity can't be read (the keychain locked, for
   * one). The Host tries again by itself every so often.
   */
  | "identity_unavailable"
  /**
   * Anything else. Usually still retrying; a link replaced by another Host
   * (close 4409) stops instead and says so in its message.
   */
  | "other"

export interface RelayLinkError {
  code: RelayErrorCode
  /** Untranslated detail for the tooltip/log; may be empty. */
  message: string
}

export interface RelayLinkStatus {
  /** `"srn"` for the hosted relay (one entry, even if SpaceRing lists
   *  several regions), `"own-<n>"` for a self-hosted one. */
  id: string
  kind: RelayKind
  name: string
  /** Normalized relay origin (`https://relay.example.com`). For `srn`, the
   *  relay currently in use, or `null` before the first token. */
  url: string | null
  enabled: boolean
  state: RelayLinkState
  error: RelayLinkError | null
  limits: RelayLimits | null
  /** SpaceRing tier (`"free"` / `"paid"`), `null` for self-hosted. */
  tier: string | null
  region: string | null
  /** Whether this relay serves the Shell (can be a QR code origin). */
  shell: boolean
}

/** The SpaceRing account as relay access sees it. */
export interface RelaySrnAccount {
  signedIn: boolean
  /** Signed in, but the login predates the `relay:host` scope. */
  needsScope: boolean
  /** Display name of the signed-in account, if any. */
  displayName: string | null
}

export interface RelayStatus {
  /** Some relay is switched on (SpaceRing or a self-hosted relay). */
  enabled: boolean
  /** This Host's relay identity, `null` until first enabled. */
  hostId: string | null
  srn: RelaySrnAccount
  /** The SpaceRing entry first (always present), then self-hosted relays in
   *  list order. */
  links: RelayLinkStatus[]
  /** Self-hosted relays allowed at most. */
  maxOwnRelays: number
  /** Whether this computer reaches its relays through its network proxy
   *  settings; `false`: always directly. */
  useProxy: boolean
  /** Devices paired through a relay that are connected right now. */
  onlineDevices: number
  pairing: RelayPairing | null
  /** The SpaceRing region. Present even while SpaceRing is off, so the
   *  region dialog shown when it is first turned on has the list and the
   *  latencies to offer. */
  srnRegion: RelaySrnRegionStatus
  /** How far SpaceRing's clock is ahead of this computer's, in seconds
   *  (negative: this computer is ahead). Only set when it is off by more
   *  than five minutes, and only once a SpaceRing token has been read. */
  clockSkewSecs: number | null
}

/** How the selected SpaceRing region stands in the current region config.
 *  `retired`: still served, but about to stop. `missing`: gone from the
 *  config (the SpaceRing links are stopped). `unset`: never chosen. */
export type SrnRegionState = "ok" | "retired" | "missing" | "unset"

/** One SpaceRing region, with this computer's latency to it. */
export interface RelaySrnRegion {
  id: string
  /** English name; `names` has the translations by app locale. */
  name: string
  names: Record<string, string>
  /** `null` until measured, or when unreachable. */
  rttMs: number | null
  /** `null` until measured. */
  reachable: boolean | null
  /** About to stop: offered only while it is the selected one. */
  retired: boolean
}

export interface RelaySrnRegionStatus {
  selected: string | null
  selectedState: SrnRegionState
  /** A switch in progress. */
  switching: { to: string } | null
  /** How the last switch ended (`at`: Unix seconds). `from` is `null` when
   *  no region was selected before. */
  lastSwitch: {
    from: string | null
    to: string
    ok: boolean
    at: number
  } | null
  /** The node in use; for diagnostics only, never shown. */
  node: string | null
  regions: RelaySrnRegion[]
  /** `rev` of the region config in effect. */
  rev: number
  /** Unix seconds of the last successful fetch of the region config. */
  refreshedAt: number | null
  /** Why the last fetch failed; cleared by the next success. */
  refreshError: string | null
}

export interface RelayPairingLink {
  relayId: string
  relayName: string
  url: string
}

/** An armed pairing: the QR code and the alternatives. */
export interface RelayPairing {
  /** The link the QR code shows (first online relay with a Shell). */
  link: string
  /** The same secret opened through each other online Shell relay. */
  alternatives: RelayPairingLink[]
  /** Unix ms. A new secret is armed automatically after use or expiry
   *  (status-changed fires). */
  expiresAt: number
}

/** Why a device is not synced to a relay. */
export interface RelayDeviceExclusion {
  relayId: string
  reason: "over_limit"
}

export interface RelayDevice {
  id: number
  name: string
  /** User agent the device sent when it paired. */
  userAgent: string
  /** Unix ms. */
  pairedAt: number
  /** Unix ms, `null` if never seen since pairing. */
  lastSeenAt: number | null
  online: boolean
  /** Relay of the live connection, `null` when offline. */
  viaRelayId: string | null
  /** Relay of the last accepted connection, `null` if never seen. */
  lastRelayId: string | null
  /** Relays this device is excluded from (per-relay device quota). */
  excludedFrom: RelayDeviceExclusion[]
  /** The device has a live (not expired) push subscription. */
  push: boolean
  /** The phone's device group: its direct-access device has the same one,
   *  and the lists show the two as one phone. `null` when alone. */
  group?: string | null
}

export interface RelayApprovalRequest {
  id: string
  deviceName: string
  userAgent: string
  relayId: string
  relayName: string
  /** How the device asks: `pair` scanned this computer's QR code;
   *  `account` is signed in to this computer's SpaceRing account and chose
   *  it from the account's computers (nothing to compare). */
  source: "pair" | "account"
  /** Six-digit comparison code, shown on both sides. Only for `pair`. */
  sas?: string
  /** Unix ms. */
  expiresAt: number
  /** No online relay has room for another device: approving is impossible
   *  until a device is removed. */
  noCapacity: boolean
}

/** What checking a self-hosted relay link found. */
export type OwnRelayProblem =
  | "invalid_link"
  | "not_https"
  | "unreachable"
  | "certificate"
  | "not_a_relay"
  | "unsupported_version"
  | "no_access_key_mode"
  | "key_rejected"
  | "duplicate"
  | "too_many"

/** Online browsers using direct access right now. */
export interface DirectAccessClients {
  online: number
}

/** A browser that got in through direct access and holds its own device
 *  token (exchanged for the shared access token on first sign-in). */
export interface DirectDevice {
  id: number
  name: string
  userAgent: string
  /** Unix ms. */
  createdAt: number
  /** Unix ms, `null` if never seen since it was added. */
  lastSeenAt: number | null
  online: boolean
  /** The device making this call. */
  current: boolean
  /** The phone's device group: its relay device has the same one, and the
   *  lists show the two as one phone. `null` when alone. */
  group?: string | null
}

/** A dialog's hold on direct-access pairing (`direct_devices_pairing_start`). */
export interface DirectPairingLease {
  /** The armed code's generation; rises with every code armed. */
  generation: number
  /** The code, when this call armed it (the caller did not show the armed
   *  one). `null` when the caller already shows it: the backend keeps only
   *  its hash. */
  code: string | null
  /** Unix ms. A new code is armed after use or expiry while a dialog holds
   *  pairing open, and announced by `DIRECT_PAIRING_CODE_EVENT`. */
  expiresAt: number
  /** What the phone is to call this computer. */
  name: string
}

/** Payload of `DIRECT_PAIRING_CODE_EVENT`. */
export interface DirectPairingCode {
  generation: number
  code: string
  /** Unix ms. */
  expiresAt: number
}

/** A device that scanned the direct-access code and waits for an answer. */
export interface DirectApprovalRequest {
  id: string
  deviceName: string
  userAgent: string
  /** The address the request came from; empty when unknown. */
  clientIp: string
  /** Unix ms. */
  expiresAt: number
  /** Set when a device already let in asks to add another way in for its
   *  phone (`lan`: direct access; `relay`: through a relay) rather than a
   *  new device asking to come in. */
  adds?: "lan" | "relay"
}

export interface DirectDevicesRemoved {
  /** The calling browser was one of them: it has to enter the access token
   *  again. */
  removedSelf: boolean
}

/** Broadcast whenever anything in `RelayStatus` changes; carries nothing,
 *  re-read the status. */
export const RELAY_STATUS_CHANGED_EVENT = "relay://status-changed"
/** Broadcast when the device list changes (pair, rename, remove, online). */
export const RELAY_DEVICES_CHANGED_EVENT = "relay://devices-changed"
/** Payload `RelayApprovalRequest`. */
export const RELAY_APPROVAL_REQUESTED_EVENT = "relay://approval-requested"
/** Payload `{ id: string }`: decided, timed out or the device left. */
export const RELAY_APPROVAL_RESOLVED_EVENT = "relay://approval-resolved"
/** Payload `DirectPairingCode`: a fresh direct-access pairing code. */
export const DIRECT_PAIRING_CODE_EVENT = "direct-pairing://code"
/** Payload `DirectApprovalRequest`. */
export const DIRECT_APPROVAL_REQUESTED_EVENT =
  "direct-pairing://approval-requested"
/** Payload `{ id: string }`: decided, timed out or the device left. */
export const DIRECT_APPROVAL_RESOLVED_EVENT =
  "direct-pairing://approval-resolved"
/** Payload `DirectAccessClients`. */
export const DIRECT_ACCESS_CLIENTS_CHANGED_EVENT =
  "web-service://clients-changed"
