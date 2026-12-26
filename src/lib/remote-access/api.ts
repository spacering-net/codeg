// Commands for remote access (Tauri command / `POST /api/<name>`). All of
// them are refused with 403 when the caller itself came in through a relay.

import { getShellTransport, getTransport } from "@/lib/transport"
import type { CallOptions } from "@/lib/transport/types"

import type {
  DirectAccessClients,
  DirectApprovalRequest,
  DirectDevice,
  DirectDevicesRemoved,
  DirectPairingLease,
  RelayApprovalRequest,
  RelayDevice,
  RelayLinkStatus,
  RelayPairing,
  RelayStatus,
} from "./types"

export async function getRelayStatus(): Promise<RelayStatus> {
  return getTransport().call("relay_get_status")
}

/** This computer's relay status, also from a remote-desktop window (whose
 *  transport is another server): the SpaceRing account in the status bar is
 *  this computer's in every window. */
export async function getLocalRelayStatus(): Promise<RelayStatus> {
  return getShellTransport().call("relay_get_status")
}

/** The SpaceRing hosted relay. Relay access is on while it or any
 *  self-hosted relay is. Turning it on registers this computer with
 *  SpaceRing when needed (errors: `srn_signed_out`, `srn_needs_scope`,
 *  `srn_host_limit`, `srn_host_removed` as `AppCommandError` detail codes). */
export async function setRelaySrnEnabled(
  enabled: boolean,
  options?: CallOptions
): Promise<RelayStatus> {
  return getTransport().call("relay_set_srn_enabled", { enabled }, options)
}

/** Select the SpaceRing region. With SpaceRing on, the backend connects to
 *  the new region before it lets go of the old one (`srnRegion.switching`,
 *  then `lastSwitch`); off, it only saves the choice. */
export async function setSrnRegion(
  regionId: string,
  options?: CallOptions
): Promise<RelayStatus> {
  return getTransport().call("relay_set_srn_region", { regionId }, options)
}

/** Fetch the region config again and measure this computer's latency to
 *  every region. The backend merges concurrent calls and keeps 10 s
 *  between them. */
export async function refreshSrnRegions(): Promise<RelayStatus> {
  return getTransport().call("relay_refresh_srn_regions")
}

/** Measure this computer's latency to every region again, without fetching
 *  the config. Each region's result comes in on its own through the status
 *  event; the backend merges calls within 10 s of the last. */
export async function measureSrnRegions(): Promise<RelayStatus> {
  return getTransport().call("relay_measure_srn_regions")
}

/** Whether devices signed in to this computer's SpaceRing account are let in
 *  without asking when they choose this computer (off by default). */
export async function getSrnAccountAutoApprove(): Promise<boolean> {
  return getTransport().call("relay_get_srn_account_auto_approve")
}

/** Let devices of this computer's SpaceRing account in without asking, or
 *  ask again. Answers the setting now in effect. */
export async function setSrnAccountAutoApprove(
  enabled: boolean,
  options?: CallOptions
): Promise<boolean> {
  return getTransport().call(
    "relay_set_srn_account_auto_approve",
    { enabled },
    options
  )
}

/** Reach this computer's relays through its network proxy settings, or
 *  always directly. A change reconnects every relay at once. */
export async function setRelayUseProxy(
  enabled: boolean,
  options?: CallOptions
): Promise<RelayStatus> {
  return getTransport().call("relay_set_use_proxy", { enabled }, options)
}

/** Check a self-hosted relay link (`https://relay.example.com/#key=crk_…`)
 *  and save it. Fails with an `AppCommandError` whose `detail` is an
 *  `OwnRelayProblem`. */
export async function addOwnRelay(
  params: {
    link: string
    name?: string | null
  },
  options?: CallOptions
): Promise<RelayLinkStatus> {
  return getTransport().call(
    "relay_add_own",
    { link: params.link, name: params.name ?? null },
    options
  )
}

export async function updateOwnRelay(
  params: {
    id: string
    name?: string | null
    enabled?: boolean | null
  },
  options?: CallOptions
): Promise<RelayLinkStatus> {
  return getTransport().call(
    "relay_update_own",
    {
      id: params.id,
      name: params.name ?? null,
      enabled: params.enabled ?? null,
    },
    options
  )
}

export async function removeOwnRelay(id: string): Promise<void> {
  return getTransport().call("relay_remove_own", { id })
}

/**
 * Keep pairing open for `holder` (one id per open dialog) and return the
 * armed pairing: a fresh secret if none was open, the shared one otherwise.
 * Calling again with the same holder renews its lease (it lapses after the
 * pairing secret's five minutes).
 */
export async function startRelayPairing(
  holder: string,
  options?: CallOptions
): Promise<RelayPairing> {
  return getTransport().call("relay_start_pairing", { holder }, options)
}

/** `holder` no longer needs pairing; it closes once no holder is left. */
export async function cancelRelayPairing(holder: string): Promise<void> {
  return getTransport().call("relay_cancel_pairing", { holder })
}

export async function listRelayDevices(): Promise<RelayDevice[]> {
  return getTransport().call("relay_list_devices")
}

export async function renameRelayDevice(
  id: number,
  name: string
): Promise<RelayDevice> {
  return getTransport().call("relay_rename_device", { id, name })
}

/** Forget the device and drop its live connections at once. */
export async function removeRelayDevice(id: number): Promise<void> {
  return getTransport().call("relay_remove_device", { id })
}

export async function listRelayApprovals(): Promise<RelayApprovalRequest[]> {
  return getTransport().call("relay_list_approvals")
}

export async function decideRelayApproval(
  id: string,
  allow: boolean,
  options?: CallOptions
): Promise<void> {
  return getTransport().call("relay_decide_approval", { id, allow }, options)
}

/** New host identity: every device must pair again; SpaceRing registers the
 *  new identity on the next connect. */
export async function resetRelayIdentity(
  options?: CallOptions
): Promise<RelayStatus> {
  return getTransport().call("relay_reset_identity", undefined, options)
}

/** Browsers connected through direct access right now (the old web
 *  service's `/ws/events` sockets, relay tunnels excluded). */
export async function getDirectAccessClients(): Promise<DirectAccessClients> {
  return getTransport().call("web_service_online_clients")
}

// Direct-access devices: unlike the relay commands above, these are open to
// a browser signed in with its own device token too (managing them from a
// phone), but never through a relay.

export async function listDirectDevices(): Promise<DirectDevice[]> {
  return getTransport().call("direct_devices_list")
}

/** Revokes the device's token and drops its connections. */
export async function removeDirectDevice(id: number): Promise<void> {
  return getTransport().call("direct_devices_remove", { id })
}

export async function removeAllDirectDevices(): Promise<DirectDevicesRemoved> {
  return getTransport().call("direct_devices_remove_all")
}

/**
 * Keep direct-access pairing open for `holder` (one id per open dialog),
 * renewing its lease (it lapses after five minutes). `known` is the
 * generation of the code the dialog shows: when it is not the armed one (or
 * none is shown), a fresh code is armed and returned, and every other dialog
 * hears of it (`DIRECT_PAIRING_CODE_EVENT`, not sent to a browser signed in
 * as a device: it confirms with the access token and learns of new codes
 * from these answers).
 */
export async function startDirectPairing(
  holder: string,
  known: number | null,
  options?: CallOptions
): Promise<DirectPairingLease> {
  return getTransport().call(
    "direct_devices_pairing_start",
    { holder, known },
    options
  )
}

/** `holder` no longer needs pairing; the code goes once no holder is left. */
export async function cancelDirectPairing(holder: string): Promise<void> {
  return getTransport().call("direct_devices_pairing_cancel", { holder })
}

export async function listDirectApprovals(): Promise<DirectApprovalRequest[]> {
  return getTransport().call("direct_devices_list_approvals")
}

/** Allowing answers once the device is added (`direct_devices_full` when
 *  there is no room); a browser signed in as a device confirms with the
 *  access token. */
export async function decideDirectApproval(
  id: string,
  allow: boolean,
  options?: CallOptions
): Promise<void> {
  return getTransport().call(
    "direct_devices_decide_approval",
    { id, allow },
    options
  )
}
