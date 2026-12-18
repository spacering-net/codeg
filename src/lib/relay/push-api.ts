// Push notifications to this device (`POST /api/push_*`). Only the Host's
// relay bridge can answer these: it tells the handlers which paired device a
// request came from, so every other caller (the desktop app, direct access)
// gets 403.

import { getTransport } from "@/lib/transport"

import { setRelayPushStatus, type PushEventId } from "./push-state"

export interface PushStatus {
  subscribed: boolean
  /** Events pushed to this device (`PushEventId`s; unknown names ignored). */
  events: string[]
  /** Pushes carry neither the conversation title nor the agent. */
  hideContent: boolean
  /** Unix ms of the last push the push service accepted. */
  lastOkAt: number | null
  /** The last push that failed: a status code or network error summary,
   *  and when (Unix ms). */
  lastError: { message: string; at: number } | null
  /** The push service said the subscription is gone (404/410); nothing is
   *  sent until the user turns push on again. */
  expired: boolean
}

export interface PushTestResult {
  ok: boolean
  /** HTTP status the push service answered, `null` on a network error. */
  status: number | null
  error: string | null
}

export interface PushSubscribeParams {
  endpoint: string
  /** b64u of the subscription's uncompressed P-256 key (65 bytes). */
  p256dh: string
  /** b64u of the subscription's auth secret (16 bytes). */
  auth: string
  events: PushEventId[]
  hideContent: boolean
}

/** Records the answer for the desktop-notification gate on the way through. */
function recorded(status: PushStatus): PushStatus {
  setRelayPushStatus(status)
  return status
}

export async function getPushStatus(): Promise<PushStatus> {
  return recorded(await getTransport().call<PushStatus>("push_get_status"))
}

/** b64u of the Host's VAPID public key (uncompressed P-256). */
export async function getPushVapidKey(): Promise<string> {
  const { key } = await getTransport().call<{ key: string }>("push_vapid_key")
  return key
}

export async function subscribePush(
  params: PushSubscribeParams
): Promise<PushStatus> {
  return recorded(
    await getTransport().call<PushStatus>("push_subscribe", { ...params })
  )
}

export async function unsubscribePush(): Promise<PushStatus> {
  return recorded(await getTransport().call<PushStatus>("push_unsubscribe"))
}

export async function updatePushSettings(params: {
  events: PushEventId[]
  hideContent: boolean
}): Promise<PushStatus> {
  return recorded(
    await getTransport().call<PushStatus>("push_settings", { ...params })
  )
}

/** Push a test notification to this device now; the push service's answer. */
export async function sendTestPush(): Promise<PushTestResult> {
  return getTransport().call<PushTestResult>("push_test")
}

/**
 * Read this device's push status into the desktop-notification gate. A
 * failed read keeps what was known (or that nothing is known yet): the gate
 * must not flip to delivering twice because one request failed.
 */
export async function refreshRelayPushStatus(): Promise<void> {
  try {
    await getPushStatus()
  } catch {
    // Kept as it was; the next read or change updates it.
  }
}
