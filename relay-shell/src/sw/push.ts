/**
 * Push notifications in the service worker: reading a push, wording it in
 * the device's language, deciding what a click on it does, and what happens
 * when the browser replaces the subscription.
 *
 * Pure apart from `handleNotificationClick` and `handleSubscriptionChange`,
 * whose effects are injected, so `src/sw.ts` only wires browser objects in
 * (`onPushSubscriptionChange` wires its own).
 */
import { pickLocale } from "../i18n/index.ts"
import {
  PUSH_RESYNC_CHANNEL,
  PUSH_RESYNC_MESSAGE,
  markPushResync,
} from "../store/push-resync.ts"
import type { Owner } from "./owner.ts"
import { SWITCHED_PATH, type SwOpenConversationMessage } from "./protocol.ts"
import { PUSH_TEXTS, type PushTexts } from "./push-text.ts"

declare const self: ServiceWorkerGlobalScope

export const PUSH_PAYLOAD_VERSION = 1

/** What happened on the computer; the same names as its event settings. */
export type PushKind =
  | "turn_complete"
  | "permission_request"
  | "question_request"
  | "error"
  | "test"

const PUSH_KINDS: readonly string[] = [
  "turn_complete",
  "permission_request",
  "question_request",
  "error",
  "test",
]

/**
 * A push as the computer sends it:
 * `{v:1, hostId, kind, conversationId, title?, agent?, reason?, source?, at}`.
 * `title`, `agent` and `source` are left out when the device hides
 * notification content.
 */
export interface PushPayload {
  hostId: string
  kind: PushKind
  /** The conversation on that computer; null only for a test push. */
  conversationId: number | null
  title: string | null
  agent: string | null
  /** Set when the question is what a stopped conversation goes on with: why
   *  what it ran on can't be used. */
  reason: string | null
  /** The name of what it ran on. */
  source: string | null
}

/** The Shell's app icon (served by the relay, like the manifest's). */
const NOTIFICATION_ICON = "/__relay/icon-192.png"

function optionalText(value: unknown): string | null {
  if (typeof value !== "string") return null
  const text = value.trim()
  return text === "" ? null : text
}

function isConversationId(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0
}

/**
 * The payload of a push, or null when it cannot be read: missing, not JSON,
 * another version, or a field of the wrong shape. A push must be shown
 * whatever it holds, so the caller falls back to a generic notification.
 */
export function parsePushPayload(text: string | null): PushPayload | null {
  if (text === null) return null
  let value: unknown
  try {
    value = JSON.parse(text)
  } catch {
    return null
  }
  if (typeof value !== "object" || value === null) return null
  const v = value as Record<string, unknown>
  if (v.v !== PUSH_PAYLOAD_VERSION) return null
  if (typeof v.hostId !== "string" || v.hostId === "") return null
  if (typeof v.kind !== "string" || !PUSH_KINDS.includes(v.kind)) return null
  const kind = v.kind as PushKind
  let conversationId: number | null = null
  if (isConversationId(v.conversationId)) {
    conversationId = v.conversationId
  } else if (kind !== "test") {
    return null
  }
  return {
    hostId: v.hostId,
    kind,
    conversationId,
    title: optionalText(v.title),
    agent: optionalText(v.agent),
    reason: optionalText(v.reason),
    source: optionalText(v.source),
  }
}

/** What the worker keeps on a notification for its click. */
export interface PushNotificationData {
  hostId: string | null
  conversationId: number | null
  kind: PushKind | null
}

export interface BuiltNotification {
  title: string
  options: {
    body: string
    icon: string
    tag?: string
    /** Alert again although a notification with this `tag` is shown. */
    renotify?: boolean
    data: PushNotificationData
  }
}

function withAgent(template: string, agent: string): string {
  // A function replacement: the name is inserted as it is, `$` and all.
  return template.replace("{agent}", () => agent)
}

function stopBody(
  texts: PushTexts,
  reason: string,
  source: string | null
): string {
  if (!source) return texts.stopGeneric
  // A reason newer than this worker reads as the last.
  const template =
    reason === "usage_limit"
      ? texts.stopLimit
      : reason === "no_balance"
        ? texts.stopBalance
        : reason === "signed_out"
          ? texts.stopSignIn
          : texts.stopUnusable
  return template.replace("{source}", () => source)
}

function eventBody(texts: PushTexts, payload: PushPayload): string {
  const agent = payload.agent
  switch (payload.kind) {
    case "turn_complete":
      return agent
        ? withAgent(texts.turnComplete, agent)
        : texts.turnCompleteGeneric
    case "permission_request":
      return agent
        ? withAgent(texts.permissionRequest, agent)
        : texts.permissionRequestGeneric
    case "question_request":
      if (payload.reason) return stopBody(texts, payload.reason, payload.source)
      return agent
        ? withAgent(texts.questionRequest, agent)
        : texts.questionRequestGeneric
    case "error":
      return agent ? withAgent(texts.error, agent) : texts.errorGeneric
    case "test":
      return texts.test
  }
}

/**
 * The notification for a push, worded in the first of `languages` the Shell
 * speaks. The conversation's title is the notification's title when the
 * push carries one; without it (content hidden, or a test) the title is the
 * app's name. Notifications of one kind and conversation replace each other
 * (`tag`), so a conversation never piles up copies of the same news, but
 * each one alerts again (`renotify`): it is a new event (another request
 * for permission, another finished turn), and replaced silently it would go
 * unnoticed.
 */
export function buildNotification(
  payload: PushPayload | null,
  languages: readonly string[]
): BuiltNotification {
  const texts = PUSH_TEXTS[pickLocale(languages)]
  if (!payload) {
    return {
      title: texts.appName,
      options: {
        body: texts.fallback,
        icon: NOTIFICATION_ICON,
        data: { hostId: null, conversationId: null, kind: null },
      },
    }
  }
  const title =
    payload.kind === "test" ? texts.appName : (payload.title ?? texts.appName)
  return {
    title,
    options: {
      body: eventBody(texts, payload),
      icon: NOTIFICATION_ICON,
      tag: payload.kind + (payload.conversationId ?? ""),
      // Only together with `tag`: browsers reject `renotify` without one.
      renotify: true,
      data: {
        hostId: payload.hostId,
        conversationId: payload.conversationId,
        kind: payload.kind,
      },
    },
  }
}

/** Reads back what `buildNotification` stored; anything else counts as none. */
export function readNotificationData(value: unknown): PushNotificationData {
  const none: PushNotificationData = {
    hostId: null,
    conversationId: null,
    kind: null,
  }
  if (typeof value !== "object" || value === null) return none
  const v = value as Record<string, unknown>
  return {
    hostId: typeof v.hostId === "string" && v.hostId !== "" ? v.hostId : null,
    conversationId: isConversationId(v.conversationId)
      ? v.conversationId
      : null,
    kind:
      typeof v.kind === "string" && PUSH_KINDS.includes(v.kind)
        ? (v.kind as PushKind)
        : null,
  }
}

// ---------------------------------------------------------------------------
// Click

/** The parts of a window client the click decision looks at. */
export interface ClickWindow {
  id: string
  frameType: string
  url: string
  focused: boolean
}

/** The worker's record of who owns the tunnel (see `owner.ts`). */
export interface ClickOwnerState {
  owner: Owner | null
  bindings: Record<string, number>
}

export type ClickPlan =
  /**
   * Focus a Shell window; `message` (if any) asks it to open a conversation.
   * `url` is opened instead if the window cannot be focused.
   */
  | {
      kind: "focus"
      clientId: string
      message: SwOpenConversationMessage | null
      url: string
    }
  /** No Shell window is open: open one at `url`. */
  | { kind: "open"; url: string }

function pathOf(url: string): string {
  try {
    return new URL(url).pathname
  } catch {
    return ""
  }
}

/**
 * The Shell window to bring forward: the owner's tab if it is open, else a
 * focused Shell tab, else any. Shell tabs are the top-level windows that are
 * not bound to a generation (every App document is, from its first request)
 * and are not the "switched" page a revoked tab was sent to.
 */
export function pickShellWindow(
  windows: readonly ClickWindow[],
  state: ClickOwnerState
): string | null {
  const shells = windows.filter(
    (w) =>
      w.frameType === "top-level" &&
      state.bindings[w.id] === undefined &&
      pathOf(w.url) !== SWITCHED_PATH
  )
  const ownerId = state.owner?.shellClientId
  const chosen =
    shells.find((w) => w.id === ownerId) ??
    shells.find((w) => w.focused) ??
    shells[0]
  return chosen?.id ?? null
}

/**
 * What a click on a notification does. A conversation is opened only when
 * the notification's computer is the one this origin's Shell serves now:
 * conversation ids are local to each computer, so on a self-hosted relay
 * where the Shell has since been paired with another computer the id would
 * open an unrelated conversation. Test pushes, unreadable ones and those of
 * another computer only bring the Shell forward.
 */
export function planNotificationClick(
  data: PushNotificationData,
  state: ClickOwnerState,
  windows: readonly ClickWindow[]
): ClickPlan {
  let message: SwOpenConversationMessage | null = null
  if (
    data.kind !== null &&
    data.kind !== "test" &&
    data.hostId !== null &&
    data.conversationId !== null &&
    state.owner?.hostId === data.hostId
  ) {
    message = {
      type: "codeg-open-conversation",
      v: 1,
      hostId: data.hostId,
      conversationId: data.conversationId,
    }
  }
  const url = message
    ? `/#open=${message.hostId}:${message.conversationId}`
    : "/"
  const target = pickShellWindow(windows, state)
  if (target === null) return { kind: "open", url }
  return { kind: "focus", clientId: target, message, url }
}

export interface ClickDeps {
  state(): Promise<ClickOwnerState>
  windows(): Promise<ClickWindow[]>
  /** Rejects when the window cannot be focused (gone, not allowed). */
  focus(clientId: string): Promise<void>
  post(clientId: string, message: SwOpenConversationMessage): Promise<void>
  openWindow(url: string): Promise<void>
}

/** Carries out `planNotificationClick`; never rejects. */
export async function handleNotificationClick(
  rawData: unknown,
  deps: ClickDeps
): Promise<void> {
  const data = readNotificationData(rawData)
  // Without the owner record nothing is forwarded; without the window list
  // a new window is opened. Either way the click does something.
  const noOwner: ClickOwnerState = { owner: null, bindings: {} }
  const [state, windows] = await Promise.all([
    deps.state().catch(() => noOwner),
    deps.windows().catch((): ClickWindow[] => []),
  ])
  const plan = planNotificationClick(data, state, windows)
  if (plan.kind === "focus") {
    let focused = true
    try {
      await deps.focus(plan.clientId)
    } catch {
      focused = false
    }
    if (focused) {
      if (plan.message) {
        try {
          await deps.post(plan.clientId, plan.message)
        } catch {
          // The window closed meanwhile; the click still brought it up.
        }
      }
      return
    }
  }
  try {
    await deps.openWindow(plan.url)
  } catch {
    // Nothing more a click can do.
  }
}

// ---------------------------------------------------------------------------
// Subscription change

/**
 * The parts of a `pushsubscriptionchange` event read here (not every
 * TypeScript lib declares the event).
 */
export interface SubscriptionChange {
  oldSubscription: {
    options: { applicationServerKey: ArrayBuffer | null }
  } | null
  newSubscription: unknown
}

export interface SubscriptionChangeDeps {
  /** Subscribes this worker's registration again under `key`. */
  subscribe(key: ArrayBuffer): Promise<unknown>
  /** Records that the computer must be told (`store/push-resync.ts`). */
  mark(): Promise<void>
  /** Tells open Shell pages to tell the computer now. */
  announce(): void
}

/**
 * The browser replaced or dropped this origin's push subscription (the push
 * service rotated it, or it expired). The computer still sends to the old
 * endpoint and would mark it expired at the first push.
 *
 * Without a new subscription one is made under the old one's key. Telling
 * the computer is not possible from here: it is reached only through a
 * Shell page's tunnel, and the worker may well be running with no page
 * open. So the change is recorded, and the Shell page reports this
 * browser's current subscription to the computer the next time its tunnel
 * is ready (`page/push-resync.ts`), at once if a page is open now. A
 * subscription the worker could not make is made there, with the key the
 * computer gives. Never rejects.
 */
export async function handleSubscriptionChange(
  change: SubscriptionChange,
  deps: SubscriptionChangeDeps
): Promise<void> {
  if ((change.newSubscription ?? null) === null) {
    const key = change.oldSubscription?.options.applicationServerKey ?? null
    if (key) {
      try {
        await deps.subscribe(key)
      } catch {
        // The page subscribes with the key the computer gives.
      }
    }
  }
  try {
    await deps.mark()
  } catch {
    // Not recorded: the computer finds the old endpoint expired at the next
    // push and the App offers to turn push on again.
    return
  }
  try {
    deps.announce()
  } catch {
    // No page hears it now; the next one that connects reports it.
  }
}

/**
 * The worker's `pushsubscriptionchange` listener (registered in `src/sw.ts`):
 * `handleSubscriptionChange` with this worker's registration and storage,
 * kept alive by `waitUntil`.
 */
export function onPushSubscriptionChange(event: Event): void {
  const e = event as ExtendableEvent & Partial<SubscriptionChange>
  const done = handleSubscriptionChange(
    {
      oldSubscription: e.oldSubscription ?? null,
      newSubscription: e.newSubscription ?? null,
    },
    {
      subscribe: (key) =>
        self.registration.pushManager.subscribe({
          userVisibleOnly: true,
          applicationServerKey: key,
        }),
      mark: markPushResync,
      announce: () => {
        if (typeof BroadcastChannel === "undefined") return
        const channel = new BroadcastChannel(PUSH_RESYNC_CHANNEL)
        channel.postMessage(PUSH_RESYNC_MESSAGE)
        channel.close()
      },
    }
  )
  e.waitUntil(done)
}
