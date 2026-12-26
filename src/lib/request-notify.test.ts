import { afterEach, describe, expect, it, vi } from "vitest"

import type { AgentRequest } from "@/lib/agent-contract"
import type { QuestionSpec } from "@/lib/types"

const h = vi.hoisted(() => ({
  notifyDesktop: vi.fn<(eventId: string, payload: unknown) => Promise<boolean>>(
    async () => true
  ),
  requestWindowAttention: vi.fn<(eventId: string) => Promise<boolean>>(
    async () => true
  ),
  playSoundEvent: vi.fn<(eventId: string) => boolean>(() => true),
  sessionNotificationPayload: vi.fn(
    (
      _key: string,
      conversationId: number | null | undefined,
      _folder: string | null | undefined,
      content: { body: string; redactedBody?: string }
    ) =>
      conversationId === 42
        ? {
            title: "Fix the flaky upload test",
            redactedTitle: "api - Codeg",
            body: `api · ${content.body}`,
            redactedBody: content.body,
          }
        : { title: "Codeg", ...content }
  ),
}))

vi.mock("@/lib/desktop-notification", () => ({
  notifyDesktop: h.notifyDesktop,
}))
vi.mock("@/lib/window-attention", () => ({
  requestWindowAttention: h.requestWindowAttention,
}))
vi.mock("@/lib/notification-sound", () => ({
  playSoundEvent: h.playSoundEvent,
}))
vi.mock("@/lib/notification-session", () => ({
  sessionNotificationPayload: h.sessionNotificationPayload,
}))
vi.mock("@/lib/i18n", () => ({
  getCurrentEffectiveAppLocale: () => "en",
}))
vi.mock("@/i18n/messages", async () => {
  const en = (await import("@/i18n/messages/en.json")).default
  return { getMessagesForLocale: async () => en }
})
vi.mock("@/lib/custom-agents", () => ({
  getAgentLabel: (agentType: string) =>
    agentType === "claude_code" ? "Claude Code" : agentType,
}))
vi.mock("@/stores/app-workspace-store", () => ({
  useAppWorkspaceStore: {
    getState: () => ({
      conversations: [{ id: 42, agent_type: "claude_code" }],
    }),
  },
}))

import {
  notifyRequestOpened,
  notifyStopAsks,
  requestDelegated,
} from "@/lib/request-notify"

const common = { request_id: "req-1", response_route: "live" } as const

const PERMISSION: AgentRequest = {
  ...common,
  type: "approval",
  subject: "tool",
  title: "rm -rf build",
  options: [],
}
const ASKED: QuestionSpec = {
  id: "q",
  question: "Which secret project?",
  header: "Q",
  multi_select: false,
  options: [],
}
const QUESTION: AgentRequest = {
  ...common,
  type: "question",
  questions: [ASKED],
}
const PLAN: AgentRequest = {
  ...common,
  type: "approval",
  subject: "plan",
  title: "Plan",
  detail: "# Plan\n\n1. Do the thing",
  options: [],
}
const FORM: AgentRequest = {
  ...common,
  type: "form",
  message: "Your token",
  fields: [],
}

const hidden = { visible: false, title: "" }

afterEach(() => {
  vi.clearAllMocks()
})

describe("notifyRequestOpened", () => {
  it("asks when the agent needs a permission", async () => {
    notifyRequestOpened(42, PERMISSION, hidden)

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("permission_request")
    expect(h.playSoundEvent).toHaveBeenCalledWith("permission_request")
    await vi.waitFor(() => expect(h.notifyDesktop).toHaveBeenCalledTimes(1))
    // Names the session it is about; the body names the agent only.
    expect(h.sessionNotificationPayload).toHaveBeenCalledWith("", 42, null, {
      body: "Claude Code: Agent requests permission to continue this turn.",
    })
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "permission_request",
      expect.objectContaining({
        title: "Fix the flaky upload test",
        redactedTitle: "api - Codeg",
        body: "api · Claude Code: Agent requests permission to continue this turn.",
      })
    )
    // The command is the agent's, and never reaches the notification.
    expect(JSON.stringify(h.notifyDesktop.mock.calls)).not.toContain("rm -rf")
  })

  it("asks when the agent asks the user a question", async () => {
    notifyRequestOpened(42, QUESTION, hidden)

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("question_request")
    expect(h.playSoundEvent).toHaveBeenCalledWith("question_request")
    await vi.waitFor(() => expect(h.notifyDesktop).toHaveBeenCalledTimes(1))
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "question_request",
      expect.objectContaining({
        body: "api · Claude Code is waiting for your answer",
      })
    )
    // The question is the agent's own prose.
    expect(JSON.stringify(h.notifyDesktop.mock.calls)).not.toContain(
      "secret project"
    )
  })

  it("asks for a plan approval under the permission switches", async () => {
    notifyRequestOpened(42, PLAN, hidden)

    expect(h.requestWindowAttention).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("permission_request")
    await vi.waitFor(() => expect(h.notifyDesktop).toHaveBeenCalledTimes(1))
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "permission_request",
      expect.objectContaining({
        body: "api · Claude Code is waiting for you to approve its plan",
      })
    )
    // The plan is the agent's own prose and never reaches the notification.
    expect(JSON.stringify(h.notifyDesktop.mock.calls)).not.toContain(
      "Do the thing"
    )
  })

  it("asks for a form as for a question", async () => {
    notifyRequestOpened(42, FORM, hidden)
    expect(h.requestWindowAttention).toHaveBeenCalledWith("question_request")
    await vi.waitFor(() =>
      expect(h.notifyDesktop).toHaveBeenCalledWith(
        "question_request",
        expect.anything()
      )
    )
  })

  it("only sounds for a request already in front of the user", async () => {
    notifyRequestOpened(42, PERMISSION, { visible: true, title: "" })
    expect(h.playSoundEvent).toHaveBeenCalledTimes(1)
    expect(h.requestWindowAttention).not.toHaveBeenCalled()
    // Nothing is waiting on a translation either.
    await Promise.resolve()
    expect(h.notifyDesktop).not.toHaveBeenCalled()
  })

  it("titles a session with no row here with the title it was given", async () => {
    notifyRequestOpened(-3, QUESTION, {
      visible: false,
      title: "New conversation",
    })
    await vi.waitFor(() => expect(h.notifyDesktop).toHaveBeenCalledTimes(1))
    expect(h.notifyDesktop).toHaveBeenCalledWith(
      "question_request",
      expect.objectContaining({
        title: "New conversation",
        redactedTitle: "Codeg",
        // No row, so no agent name to give.
        body: "Agent is waiting for your answer",
      })
    )
  })
})

describe("notifyStopAsks", () => {
  it("asks as for a question, with the name only where content may show", () => {
    notifyStopAsks(42, {
      body: "Work reached its weekly limit",
      redactedBody: "A conversation stopped",
    })
    expect(h.playSoundEvent).toHaveBeenCalledExactlyOnceWith("question_request")
    expect(h.requestWindowAttention).toHaveBeenCalledExactlyOnceWith(
      "question_request"
    )
    expect(h.sessionNotificationPayload).toHaveBeenCalledExactlyOnceWith(
      "",
      42,
      null,
      {
        body: "Work reached its weekly limit",
        redactedBody: "A conversation stopped",
      }
    )
    expect(h.notifyDesktop).toHaveBeenCalledExactlyOnceWith(
      "question_request",
      expect.objectContaining({ title: "Fix the flaky upload test" })
    )
  })
})

describe("requestDelegated", () => {
  const both = { bot_id: 1, questions: true, plans: true }

  it("holds back questions and plan approvals the assistant answers", () => {
    expect(requestDelegated(both, QUESTION)).toBe(true)
    expect(requestDelegated(both, PLAN)).toBe(true)
    expect(requestDelegated({ ...both, plans: false }, PLAN)).toBe(false)
    expect(requestDelegated({ ...both, questions: false }, QUESTION)).toBe(
      false
    )
  })

  it("leaves a secret, a tool approval, a form and no delegate to the owner", () => {
    const secret: AgentRequest = {
      ...common,
      type: "question",
      questions: [{ ...ASKED, is_secret: true }],
    }
    expect(requestDelegated(both, secret)).toBe(false)
    expect(requestDelegated(both, PERMISSION)).toBe(false)
    // A form is the owner's to fill in, questions delegated or not.
    expect(requestDelegated(both, FORM)).toBe(false)
    expect(requestDelegated(null, QUESTION)).toBe(false)
  })
})
