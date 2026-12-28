import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

// Exercise the real Streamdown pipeline for the plan markdown; only the
// link-safety hook is stubbed (no bearing on plan rendering), mirroring
// plan-mode-card.test.tsx.
vi.mock("@/components/ai-elements/link-safety", () => ({
  useStreamdownLinkSafety: () => ({ enabled: false }),
}))
vi.mock("@/stores/conversation-runtime/store", () => ({
  useConversationRuntimeStore: (select: (state: unknown) => unknown) =>
    select({}),
}))
vi.mock("@/stores/conversation-runtime/selectors", () => ({
  selectTranscriptItem: () => null,
}))

import { PlanApprovalCard, PlanRequestCard } from "./plan-approval-card"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import zhMessages from "@/i18n/messages/zh-CN.json"
import type { RequestAnswer } from "@/lib/agent-contract"
import type { ApprovalRequest } from "@/lib/permission-request"
import type { PendingPlanApprovalState, PlanApprovalAnswer } from "@/lib/types"

function make(plan: string): PendingPlanApprovalState {
  return {
    approval_id: "ap-1",
    tool_call_id: "call-1",
    plan_markdown: plan,
    created_at: "2026-01-01T00:00:00Z",
  }
}

function renderCard(
  approval: PendingPlanApprovalState,
  onAnswer: (
    approvalId: string,
    answer: PlanApprovalAnswer
  ) => void | Promise<void> = vi.fn()
) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <PlanApprovalCard approval={approval} onAnswer={onAnswer} />
    </NextIntlClientProvider>
  )
  return onAnswer
}

describe("PlanApprovalCard", () => {
  it("renders the plan markdown and the three actions", async () => {
    renderCard(make("# Migration plan\n\n- step one"))
    await waitFor(() =>
      expect(screen.getByText("Migration plan")).toBeInTheDocument()
    )
    expect(
      screen.getByRole("button", { name: "Approve & build" })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Request changes" })
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Abandon" })).toBeInTheDocument()
  })

  it("approves with an approve decision", () => {
    const onAnswer = renderCard(make("plan"))
    fireEvent.click(screen.getByRole("button", { name: "Approve & build" }))
    expect(onAnswer).toHaveBeenCalledWith("ap-1", {
      decision: "approve",
      feedback: null,
    })
  })

  it("abandons with an abandon decision", () => {
    const onAnswer = renderCard(make("plan"))
    fireEvent.click(screen.getByRole("button", { name: "Abandon" }))
    expect(onAnswer).toHaveBeenCalledWith("ap-1", {
      decision: "abandon",
      feedback: null,
    })
  })

  it("request-changes reveals a textarea and submits the trimmed feedback", () => {
    const onAnswer = renderCard(make("plan"))
    // Not requested yet: no feedback textarea.
    expect(screen.queryByPlaceholderText("What should change?")).toBeNull()

    fireEvent.click(screen.getByRole("button", { name: "Request changes" }))
    const textarea = screen.getByPlaceholderText("What should change?")

    // Send stays disabled until non-empty feedback is typed.
    const send = screen.getByRole("button", { name: "Send" })
    expect(send).toBeDisabled()

    fireEvent.change(textarea, { target: { value: "  use SSE  " } })
    expect(send).not.toBeDisabled()
    fireEvent.click(send)
    expect(onAnswer).toHaveBeenCalledWith("ap-1", {
      decision: "request_changes",
      feedback: "use SSE",
    })
  })

  it("shows the empty-plan notice when no plan was written", () => {
    renderCard(make("   "))
    expect(
      screen.getByText(
        "The agent didn't write a plan. Approve to start building, or request changes."
      )
    ).toBeInTheDocument()
    // Actions still available so the user can approve or push back.
    expect(
      screen.getByRole("button", { name: "Approve & build" })
    ).toBeInTheDocument()
  })
})

function planRequest(
  overrides: Partial<ApprovalRequest> = {}
): ApprovalRequest {
  return {
    request_id: "req-plan",
    response_route: "live",
    type: "approval",
    subject: "plan",
    title: "Ready to code?",
    detail: "# Migration plan\n\n- step one",
    options: [
      {
        option_id: "acceptEdits",
        label: "Yes, and auto-accept edits",
        intent: { action: "allow", scope: "session" },
        target_mode: "acceptEdits",
      },
      {
        option_id: "default",
        label: "Yes, and manually approve edits",
        intent: { action: "allow", scope: "once" },
        target_mode: "default",
      },
    ],
    ...overrides,
  }
}

function renderRequest(
  request: ApprovalRequest,
  onRespond: (answer: RequestAnswer) => void | Promise<unknown> = vi.fn()
) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <PlanRequestCard request={request} onRespond={onRespond} />
    </NextIntlClientProvider>
  )
  return onRespond
}

describe("PlanRequestCard", () => {
  it("renders the plan above the agent's own options", async () => {
    renderRequest(planRequest())
    await waitFor(() =>
      expect(screen.getByText("Migration plan")).toBeInTheDocument()
    )
    expect(
      screen.getByRole("button", { name: "Yes, and auto-accept edits" })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Yes, and manually approve edits" })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Request changes" })
    ).toBeInTheDocument()
  })

  it("answers with the option picked", () => {
    const onRespond = renderRequest(planRequest())
    fireEvent.click(
      screen.getByRole("button", { name: "Yes, and auto-accept edits" })
    )
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "acceptEdits",
    })
  })

  it("says a driver's options in the user's language", () => {
    const onRespond = vi.fn()
    render(
      <NextIntlClientProvider locale="zh-CN" messages={zhMessages}>
        <PlanRequestCard
          request={planRequest({
            options: [
              {
                option_id: "plan-acceptEdits",
                label: "Yes, auto-accept edits",
                intent: { action: "allow", scope: "session" },
                target_mode: "acceptEdits",
              },
              {
                option_id: "plan-dontAsk",
                label: "Yes, and continue in dontAsk",
                intent: { action: "allow", scope: "session" },
                target_mode: "dontAsk",
                subject: "dontAsk",
              },
              {
                option_id: "keep-planning",
                label: "No, keep planning",
                intent: { action: "reject", scope: "once" },
              },
            ],
          })}
          onRespond={onRespond}
          agentType="claude_code"
        />
      </NextIntlClientProvider>
    )
    expect(
      screen.getByRole("group", {
        name: zhMessages.Folder.chat.planApproval.title,
      })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: /^是，.*dontAsk/ })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "否，继续规划" })
    ).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "是，自动接受编辑" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "plan-acceptEdits",
    })
  })

  it.each([
    ["on the desktop", false],
    ["on the phone", true],
  ])(
    "keeps every button within a bounded part that scrolls, however long one is, %s",
    (_name, phone) => {
      const label = Array.from({ length: 60 }, (_, i) => `line ${i}`).join("\n")
      const card = (
        <PlanRequestCard
          request={planRequest({
            options: [
              {
                option_id: "long",
                label,
                intent: { action: "allow", scope: "once" },
              },
              {
                option_id: "keep-planning",
                label: "No, keep planning",
                intent: { action: "reject", scope: "once" },
              },
            ],
          })}
          onRespond={() => {}}
        />
      )
      render(
        <NextIntlClientProvider locale="en" messages={enMessages}>
          {phone ? <MobileUiProvider>{card}</MobileUiProvider> : card}
        </NextIntlClientProvider>
      )
      const allow = screen.getByRole("button", { name: /^line 0\s/ })
      expect(allow.textContent).toBe(label)
      const options = allow.closest(".overflow-y-auto")
      expect(options?.className).toMatch(/(^| )max-h-\[/)
      for (const name of ["No, keep planning", "Request changes"]) {
        expect(options).toContainElement(screen.getByRole("button", { name }))
      }
      // The plan above them can't push them out of the card either.
      expect(options?.parentElement?.className).toMatch(/(^| )max-h-\[/)
    }
  )

  it("words an approval the agent gave no label", () => {
    const onRespond = renderRequest(
      planRequest({
        options: [
          {
            option_id: "approve",
            label: "",
            intent: { action: "allow", scope: "once" },
          },
        ],
      })
    )
    fireEvent.click(screen.getByRole("button", { name: "Approve & build" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "approve",
    })
  })

  it("declines with the trimmed revision notes on request changes", () => {
    const onRespond = renderRequest(planRequest())
    fireEvent.click(screen.getByRole("button", { name: "Request changes" }))
    const send = screen.getByRole("button", { name: "Send" })
    expect(send).toBeDisabled()
    fireEvent.change(screen.getByPlaceholderText("What should change?"), {
      target: { value: "  use SSE  " },
    })
    fireEvent.click(send)
    expect(onRespond).toHaveBeenCalledWith({
      type: "decline",
      feedback: "use SSE",
    })
  })

  it("offers Abandon only when the agent has no rejection of its own", () => {
    const onRespond = renderRequest(planRequest())
    fireEvent.click(screen.getByRole("button", { name: "Abandon" }))
    expect(onRespond).toHaveBeenCalledWith({ type: "decline" })
  })

  it("leaves the rejection to the agent's option when it has one", () => {
    renderRequest(
      planRequest({
        options: [
          {
            option_id: "approve",
            label: "Approve",
            intent: { action: "allow", scope: "once" },
          },
          {
            option_id: "keep-planning",
            label: "Keep planning",
            intent: { action: "reject", scope: "once" },
          },
        ],
      })
    )
    expect(
      screen.getByRole("button", { name: "Keep planning" })
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Abandon" })).toBeNull()
  })

  it("shows the empty-plan notice when no plan was written", () => {
    renderRequest(planRequest({ detail: "   " }))
    expect(
      screen.getByText(
        "The agent didn't write a plan. Approve to start building, or request changes."
      )
    ).toBeInTheDocument()
  })

  it("locks while the answer is out and stays locked once it went through", async () => {
    let resolve: (value: unknown) => void = () => {}
    const onRespond = vi.fn<(answer: RequestAnswer) => Promise<unknown>>(
      () =>
        new Promise((res) => {
          resolve = res
        })
    )
    renderRequest(planRequest(), onRespond)
    const approve = screen.getByRole("button", {
      name: "Yes, and auto-accept edits",
    })
    fireEvent.click(approve)
    expect(approve).toBeDisabled()
    expect(
      screen.getByRole("button", { name: "Request changes" })
    ).toBeDisabled()

    await act(async () => resolve("gone"))
    expect(approve).toBeDisabled()
    expect(screen.queryByRole("alert")).toBeNull()
  })
})
