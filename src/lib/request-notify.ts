/**
 * The page's own notice of a request opening: the sound, the OS notification
 * and the window-attention request a permission, a question or a plan
 * approval raised before they became open requests. Intake calls
 * {@link notifyRequestOpened} once for each `request.open` this client hadn't
 * seen, so a replayed or re-hydrated request never notifies twice.
 *
 * The notification body names the agent only: a question's text, a plan or a
 * command is the agent's own prose, and an OS notification centre keeps its
 * payload past the conversation.
 */

import type { AgentRequest } from "@/lib/agent-contract"
import { delegatesPlan, delegatesQuestion } from "@/lib/ask-delegate"
import { getAgentLabel } from "@/lib/custom-agents"
import { notifyDesktop } from "@/lib/desktop-notification"
import { getCurrentEffectiveAppLocale } from "@/lib/i18n"
import { sessionNotificationPayload } from "@/lib/notification-session"
import { playSoundEvent } from "@/lib/notification-sound"
import { requestCardKind } from "@/lib/permission-request"
import type { AskDelegate } from "@/lib/types"
import { requestWindowAttention } from "@/lib/window-attention"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

/** What a request is announced as. */
export type RequestNotice = "permission" | "question" | "plan"

function noticeOf(request: AgentRequest): RequestNotice {
  switch (requestCardKind(request)) {
    case "plan":
      return "plan"
    case "question":
    case "form":
    case "url":
      return "question"
    default:
      return "permission"
  }
}

/**
 * The switches it asks under, for the sound as for the notification. A plan
 * approval asks under the permission switches, as Claude Code's ExitPlanMode
 * always arrived as a permission request: every plan approval reads the same
 * whichever agent raised it.
 */
function eventIdOf(
  notice: RequestNotice
): "question_request" | "permission_request" {
  return notice === "question" ? "question_request" : "permission_request"
}

/**
 * Whether the assistant that dispatched the session answers `request` for its
 * owner (personal agent 7.3.1), so this window holds back its notification:
 * its questions — except one asking for a secret — and its plan approvals.
 * A form or a link is the owner's to fill in, and still notifies.
 * Intake passes `visible: true` for such a request.
 */
export function requestDelegated(
  delegate: AskDelegate | null | undefined,
  request: AgentRequest
): boolean {
  switch (requestCardKind(request)) {
    case "question":
      return (
        request.type === "question" &&
        delegatesQuestion(delegate, request.questions)
      )
    case "plan":
      return delegatesPlan(delegate)
    default:
      return false
  }
}

// ── Messages ──

const FALLBACK_MESSAGES = {
  permission: "Agent requests permission to continue this turn.",
  question: "{agent} is waiting for your answer",
  plan: "{agent} is waiting for you to approve its plan",
} as const

const MESSAGE_KEYS = {
  permission: "Folder.chat.permissionDialog.subtitle",
  question: "Folder.chat.acpConnections.notificationQuestion",
  plan: "Folder.chat.acpConnections.notificationPlanApproval",
} as const

function lookupMessage(messages: unknown, key: string): string | null {
  let node = messages
  for (const part of key.split(".")) {
    if (!node || typeof node !== "object") return null
    node = (node as Record<string, unknown>)[part]
  }
  return typeof node === "string" && node.trim() ? node : null
}

// Outside React there is no translator at hand, so the message is read from
// the catalogue of the language the app shows, loaded only when needed.
async function noticeMessage(notice: RequestNotice): Promise<string> {
  try {
    const { getMessagesForLocale } = await import("@/i18n/messages")
    const messages = await getMessagesForLocale(getCurrentEffectiveAppLocale())
    const text = lookupMessage(messages, MESSAGE_KEYS[notice])
    if (text) return text
  } catch {
    // Fall back to English below.
  }
  return FALLBACK_MESSAGES[notice]
}

/** The body: a fixed localized string and the agent's name, naming nothing
 *  of the user's — so it needs no redacted variant. */
export async function requestNoticeBody(
  notice: RequestNotice,
  agent: string
): Promise<string> {
  const text = await noticeMessage(notice)
  if (notice === "permission") return `${agent}: ${text}`
  return text.replace("{agent}", agent)
}

function agentOf(conversationId: number): string {
  const conversation = useAppWorkspaceStore
    .getState()
    .conversations.find((c) => c.id === conversationId)
  return conversation ? getAgentLabel(conversation.agent_type) : "Agent"
}

/**
 * Announce a request that just opened in `conversationId`.
 *
 * - The sound plays under the user's sound settings, for every request.
 * - The OS notification and the window-attention request are left out while
 *   the request is `visible` — on screen in front of the user, or answered
 *   for them by the dispatching assistant ({@link requestDelegated}) — and
 *   otherwise go through the same switches, window-state gate and cooldowns
 *   as before (`notifyDesktop`, `requestWindowAttention`).
 * - The notification is titled with the session's title and names its
 *   folder (`sessionNotificationPayload`); `title` names the session when the
 *   conversation has no row this window knows (a draft, a sub-agent).
 */
export function notifyRequestOpened(
  conversationId: number,
  request: AgentRequest,
  ctx: { visible: boolean; title: string }
): void {
  const notice = noticeOf(request)
  const eventId = eventIdOf(notice)
  playSoundEvent(eventId)
  if (ctx.visible) return
  void requestWindowAttention(eventId)
  void requestNoticeBody(notice, agentOf(conversationId)).then((body) => {
    const payload = sessionNotificationPayload("", conversationId, null, {
      body,
    })
    const title = ctx.title.trim()
    return notifyDesktop(
      eventId,
      payload.redactedTitle === undefined && title
        ? { ...payload, title, redactedTitle: payload.title }
        : payload
    )
  })
}

/**
 * Announce that `conversationId` stopped and asks how to go on: like a
 * question, under its switches. `body` names what the conversation ran on,
 * which is the user's own word for it; `redactedBody` doesn't.
 */
export function notifyStopAsks(
  conversationId: number,
  words: { body: string; redactedBody: string }
): void {
  playSoundEvent("question_request")
  void requestWindowAttention("question_request")
  void notifyDesktop(
    "question_request",
    sessionNotificationPayload("", conversationId, null, words)
  )
}
