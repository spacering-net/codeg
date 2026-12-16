// Whether this device takes the Host's push notifications, for code on the
// event path that must not wait on a request to know.
//
// Inside the relay Shell an event that this device is pushed would otherwise
// alert twice — once as the app's own browser notification while the page is
// hidden but its tunnel still up, once as the push — and the app's own copy
// would show the conversation title even when the push was set to hide it. So
// while push is on, these events go through the push alone. Kept free of the
// transport so the desktop-notification gate can import it cheaply; the push
// API module feeds it.

import { isRelayEmbedded } from "./embedded"
import type { PushStatus } from "./push-api"

/** The events the Host pushes, in display order. Names match the desktop
 *  notification events. */
export const PUSH_EVENT_IDS = [
  "turn_complete",
  "permission_request",
  "question_request",
  "error",
] as const

export type PushEventId = (typeof PUSH_EVENT_IDS)[number]

export function isPushEventId(value: string): value is PushEventId {
  return (PUSH_EVENT_IDS as readonly string[]).includes(value)
}

/** `null` until a read of this device's status has succeeded. */
let pushOn: boolean | null = null

/**
 * Record the latest push status of this device. An expired subscription
 * delivers nothing, so it counts as off: the app's own notifications come
 * back until the user turns push on again.
 */
export function setRelayPushStatus(status: PushStatus): void {
  pushOn = status.subscribed && !status.expired
}

/**
 * Whether the push, not the app's own notification, handles `eventId`. Until
 * the status is known the push is assumed to: a device that takes push would
 * otherwise alert twice, and the read is retried whenever the transport is
 * (re)connected.
 */
export function relayPushHandles(eventId: string): boolean {
  return (pushOn ?? true) && isPushEventId(eventId) && isRelayEmbedded()
}

/** Test seam: forget the recorded status. */
export function resetRelayPushStateForTests(): void {
  pushOn = null
}
