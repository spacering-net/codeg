import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { renderHook } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

vi.mock("@/components/ai-elements/message", () => ({
  MessageResponse: ({ children }: { children: string }) => (
    <div data-testid="markdown-response">{children}</div>
  ),
}))
vi.mock("@/stores/conversation-runtime/store", () => ({
  useConversationRuntimeStore: (select: (state: unknown) => unknown) =>
    select({}),
}))
vi.mock("@/stores/conversation-runtime/selectors", () => ({
  selectTranscriptItem: () => null,
}))

import enMessages from "@/i18n/messages/en.json"
import type { ApprovalRequest, QuestionRequest } from "@/lib/permission-request"
import type { PendingPlanApprovalState } from "@/lib/types"

import { PermissionAnswerRefusedError } from "@/lib/extensions/acp-compat"

import {
  firstNonEmptyLine,
  useBlockingCardCollapse,
  useBlockingCardResponse,
} from "./blocking-card-collapse"
import { PermissionDialog } from "./permission-dialog"
import { PlanApprovalCard } from "./plan-approval-card"
import { QuestionDialog } from "./question-dialog"

const MSG = enMessages.Folder.chat
const EXPAND = MSG.blockingCard.expand
const COLLAPSE = MSG.blockingCard.collapse

function withIntl(ui: React.ReactElement) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

/** A promise settled from outside, as a host's send is. */
function deferred() {
  let resolve!: () => void
  let reject!: (e: unknown) => void
  const promise = new Promise<void>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe("useBlockingCardCollapse", () => {
  it("toggles, opens on expand(), and opens again for a new request", () => {
    const { result, rerender } = renderHook(
      ({ id, locked }: { id: string | null; locked: boolean }) =>
        useBlockingCardCollapse(id, { locked }),
      { initialProps: { id: "a", locked: false } }
    )
    expect(result.current.collapsed).toBe(false)
    act(() => result.current.toggle())
    expect(result.current.collapsed).toBe(true)
    act(() => result.current.expand())
    expect(result.current.collapsed).toBe(false)
    act(() => result.current.toggle())
    rerender({ id: "b", locked: false })
    expect(result.current.collapsed).toBe(false)
  })

  it("is held open while locked, and stays open once unlocked", () => {
    const { result, rerender } = renderHook(
      ({ locked }: { locked: boolean }) =>
        useBlockingCardCollapse("a", { locked }),
      { initialProps: { locked: false } }
    )
    act(() => result.current.toggle())
    expect(result.current.collapsed).toBe(true)
    rerender({ locked: true })
    expect(result.current.collapsed).toBe(false)
    rerender({ locked: false })
    expect(result.current.collapsed).toBe(false)
  })
})

describe("useBlockingCardResponse", () => {
  it("keeps an outcome for its own request, idle again for the next", () => {
    const { result, rerender } = renderHook(
      ({ id }: { id: string | null }) => useBlockingCardResponse(id),
      { initialProps: { id: "a" as string | null } }
    )
    expect(result.current.state).toBe("idle")
    act(() => result.current.record("a", "sending"))
    expect(result.current.state).toBe("sending")
    act(() => result.current.record("a", "failed"))
    expect(result.current.state).toBe("failed")
    // Another request on the card: idle at once, on the first render.
    rerender({ id: "b" })
    expect(result.current.state).toBe("idle")
    // A late settlement for the request that left is dropped.
    act(() => result.current.record("a", "failed"))
    expect(result.current.state).toBe("idle")
  })
})

describe("firstNonEmptyLine", () => {
  it("skips blank lines and trims", () => {
    expect(firstNonEmptyLine("\n   \n  Which file?  \nmore")).toBe(
      "Which file?"
    )
    expect(firstNonEmptyLine(" \n\t")).toBe("")
  })

  it("reads each line through the cleaner first", () => {
    const strip = (line: string) => line.replace(/^[#>*\-\s]+/, "")
    expect(firstNonEmptyLine("## \n# Plan\n- step", strip)).toBe("Plan")
  })
})

const permission = (id: string): ApprovalRequest => ({
  request_id: id,
  response_route: "live",
  type: "approval",
  subject: "tool",
  title: `run ${id}`,
  options: [
    {
      option_id: "allow",
      label: "Allow once",
      intent: { action: "allow", scope: "once" },
    },
    {
      option_id: "reject",
      label: "Reject",
      intent: { action: "reject", scope: "once" },
    },
  ],
})

describe("PermissionDialog expand / collapse", () => {
  it("folds to its header with no option offered, and opens again", () => {
    render(
      withIntl(
        <PermissionDialog request={permission("r1")} onRespond={vi.fn()} />
      )
    )
    fireEvent.click(screen.getByRole("button", { name: COLLAPSE }))
    expect(screen.getByText("run r1")).toBeVisible()
    expect(screen.queryByRole("button", { name: "Allow once" })).toBeNull()
    const toggle = screen.getByRole("button", { name: EXPAND })
    expect(toggle).toHaveAttribute("aria-expanded", "false")
    fireEvent.click(toggle)
    expect(screen.getByRole("button", { name: "Allow once" })).toBeVisible()
  })

  it("opens for the next request", () => {
    const { rerender } = render(
      withIntl(
        <PermissionDialog request={permission("r1")} onRespond={vi.fn()} />
      )
    )
    fireEvent.click(screen.getByRole("button", { name: COLLAPSE }))
    rerender(
      withIntl(
        <PermissionDialog request={permission("r2")} onRespond={vi.fn()} />
      )
    )
    expect(screen.getByRole("button", { name: "Allow once" })).toBeVisible()
  })

  it("keeps a void host as before: no in-flight state", () => {
    const onRespond = vi.fn()
    render(
      withIntl(
        <PermissionDialog request={permission("r1")} onRespond={onRespond} />
      )
    )
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "allow",
    })
    expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled()
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeEnabled()
  })

  it("waits on a promise host: locked while out, an inline error and usable options on failure", async () => {
    const send = deferred()
    render(
      withIntl(
        <PermissionDialog
          request={permission("r1")}
          onRespond={() => send.promise}
        />
      )
    )
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    expect(screen.getByRole("button", { name: "Allow once" })).toBeDisabled()
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeDisabled()
    await act(async () => send.reject(new Error("nope")))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      MSG.permissionDialog.respondFailed
    )
    expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled()
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeEnabled()
  })

  it("shows no inline error for a refused answer — the host toasts it — and offers the options again", async () => {
    const send = deferred()
    render(
      withIntl(
        <PermissionDialog
          request={permission("r1")}
          onRespond={() => send.promise}
        />
      )
    )
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    expect(screen.getByRole("button", { name: "Allow once" })).toBeDisabled()
    await act(async () =>
      send.reject(new PermissionAnswerRefusedError("still deciding"))
    )
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled()
    )
    expect(screen.queryByRole("alert")).toBeNull()
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeEnabled()
  })

  it("drops a rejection that comes back after the next request is on the card", async () => {
    const send = deferred()
    const onRespond = () => send.promise
    const { rerender } = render(
      withIntl(
        <PermissionDialog request={permission("r1")} onRespond={onRespond} />
      )
    )
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }))
    rerender(
      withIntl(
        <PermissionDialog request={permission("r2")} onRespond={onRespond} />
      )
    )
    await act(async () => send.reject(new Error("late")))
    expect(screen.queryByRole("alert")).toBeNull()
    expect(screen.getByRole("button", { name: "Allow once" })).toBeEnabled()
  })
})

const question = (id: string, text = "Which file?"): QuestionRequest => ({
  request_id: id,
  response_route: "live",
  type: "question",
  questions: [
    {
      id: `${id}-q`,
      question: text,
      header: "",
      multi_select: false,
      options: [],
    },
  ],
})
const answerBox = () =>
  screen.getByPlaceholderText(
    MSG.questionDialog.placeholder
  ) as HTMLTextAreaElement

describe("QuestionDialog expand / collapse", () => {
  it("folds to its title and the question's first line, keeping what is typed", () => {
    render(
      withIntl(
        <QuestionDialog
          request={question("q1", "\nWhich file?\nmore")}
          onRespond={vi.fn()}
        />
      )
    )
    fireEvent.change(answerBox(), { target: { value: "draft" } })
    fireEvent.click(screen.getByRole("button", { name: COLLAPSE }))
    expect(screen.getByText("Which file?")).toBeVisible()
    expect(answerBox()).not.toBeVisible()
    fireEvent.click(screen.getByRole("button", { name: EXPAND }))
    expect(answerBox().value).toBe("draft")
  })

  it("keeps the answer, locked, once the host resolves — the card goes with the request", async () => {
    const send = deferred()
    render(
      withIntl(
        <QuestionDialog
          request={question("q1")}
          onRespond={() => send.promise}
        />
      )
    )
    fireEvent.change(answerBox(), { target: { value: "yes" } })
    fireEvent.click(screen.getByRole("button", { name: /Send/ }))
    expect(answerBox().value).toBe("yes")
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeDisabled()
    await act(async () => send.resolve())
    expect(answerBox().value).toBe("yes")
    expect(screen.getByRole("button", { name: /Send/ })).toBeDisabled()
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("keeps the answer and says so when the host rejects", async () => {
    const send = deferred()
    render(
      withIntl(
        <QuestionDialog
          request={question("q1")}
          onRespond={() => send.promise}
        />
      )
    )
    fireEvent.change(answerBox(), { target: { value: "yes" } })
    fireEvent.click(screen.getByRole("button", { name: /Send/ }))
    await act(async () => send.reject(new Error("not sent")))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      MSG.questionDialog.sendFailed
    )
    expect(answerBox().value).toBe("yes")
    expect(screen.getByRole("button", { name: /Send/ })).toBeEnabled()
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeEnabled()
  })

  it("drops a settlement for a question no longer on the card", async () => {
    const send = deferred()
    const onRespond = () => send.promise
    const { rerender } = render(
      withIntl(
        <QuestionDialog request={question("q1")} onRespond={onRespond} />
      )
    )
    fireEvent.change(answerBox(), { target: { value: "old" } })
    fireEvent.click(screen.getByRole("button", { name: /Send/ }))
    rerender(
      withIntl(
        <QuestionDialog request={question("q2")} onRespond={onRespond} />
      )
    )
    fireEvent.change(answerBox(), { target: { value: "new" } })
    await act(async () => send.reject(new Error("late")))
    expect(screen.queryByRole("alert")).toBeNull()
    expect(answerBox().value).toBe("new")
    expect(screen.getByRole("button", { name: /Send/ })).toBeEnabled()
  })
})

const approval = (id: string): PendingPlanApprovalState => ({
  approval_id: id,
  tool_call_id: `call-${id}`,
  plan_markdown: "# Migrate the store\n\n- step one",
  created_at: "2026-01-01T00:00:00Z",
})

describe("PlanApprovalCard expand / collapse", () => {
  it("folds to its title and the plan's first line, keeping the notes being written", () => {
    render(
      withIntl(
        <PlanApprovalCard approval={approval("a1")} onAnswer={vi.fn()} />
      )
    )
    fireEvent.click(
      screen.getByRole("button", { name: MSG.planApproval.requestChanges })
    )
    fireEvent.change(
      screen.getByPlaceholderText(MSG.planApproval.feedbackPlaceholder),
      { target: { value: "smaller steps" } }
    )
    fireEvent.click(screen.getByRole("button", { name: COLLAPSE }))
    expect(screen.getByText("Migrate the store")).toBeVisible()
    expect(
      screen.queryByRole("button", { name: MSG.planApproval.sendChanges })
    ).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: EXPAND }))
    expect(
      screen.getByPlaceholderText(MSG.planApproval.feedbackPlaceholder)
    ).toHaveValue("smaller steps")
  })

  it("is held open while a decision is out, and shows a failure open", async () => {
    const send = deferred()
    render(
      withIntl(
        <PlanApprovalCard
          approval={approval("a1")}
          onAnswer={() => send.promise}
        />
      )
    )
    fireEvent.click(
      screen.getByRole("button", { name: MSG.planApproval.approve })
    )
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeDisabled()
    await act(async () => send.reject(new Error("no")))
    expect(await screen.findByText(MSG.planApproval.submitError)).toBeVisible()
    expect(screen.getByRole("button", { name: COLLAPSE })).toBeEnabled()
  })

  it("opens for the next approval", () => {
    const { rerender } = render(
      withIntl(
        <PlanApprovalCard approval={approval("a1")} onAnswer={vi.fn()} />
      )
    )
    fireEvent.click(screen.getByRole("button", { name: COLLAPSE }))
    rerender(
      withIntl(
        <PlanApprovalCard approval={approval("a2")} onAnswer={vi.fn()} />
      )
    )
    expect(
      screen.getByRole("button", { name: MSG.planApproval.approve })
    ).toBeVisible()
  })
})
