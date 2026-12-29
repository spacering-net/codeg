import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import { QuestionDialog } from "./question-dialog"
import enMessages from "@/i18n/messages/en.json"
import type { RequestAnswer } from "@/lib/agent-contract"
import type { QuestionRequest } from "@/lib/permission-request"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

vi.mock("@/stores/conversation-runtime/store", () => ({
  useConversationRuntimeStore: (select: (state: unknown) => unknown) =>
    select({}),
}))
vi.mock("@/stores/conversation-runtime/selectors", () => ({
  selectTranscriptItem: () => null,
}))

function renderWithIntl(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

function question(requestId: string, text: string): QuestionRequest {
  return {
    request_id: requestId,
    response_route: "live",
    type: "question",
    questions: [
      {
        id: `${requestId}-q`,
        question: text,
        header: "",
        multi_select: false,
        options: [],
      },
    ],
  }
}

describe("QuestionDialog", () => {
  it("returns nothing without a request", () => {
    const { container } = renderWithIntl(
      <QuestionDialog request={null} onRespond={() => {}} />
    )
    expect(container.firstChild).toBeNull()
  })

  it("renders the title plus the question text", () => {
    renderWithIntl(
      <QuestionDialog
        request={question("r-1", "Which file should I edit?")}
        onRespond={() => {}}
      />
    )
    const title = screen.getByText("Agent is asking a question")
    expect(decorPartOf(title, "notice")).not.toBeNull()
    expect(screen.getByText("Which file should I edit?")).toBeInTheDocument()
  })

  it("disables Send until the answer has non-whitespace content", () => {
    renderWithIntl(
      <QuestionDialog request={question("r-2", "?")} onRespond={() => {}} />
    )
    const sendBtn = screen.getByRole("button", { name: /Send/i })
    expect(sendBtn).toBeDisabled()

    const textarea = screen.getByPlaceholderText("Type your answer...")
    fireEvent.change(textarea, { target: { value: "   " } })
    expect(sendBtn).toBeDisabled()

    fireEvent.change(textarea, { target: { value: "yes" } })
    expect(sendBtn).not.toBeDisabled()
  })

  it("answers the question with the trimmed text", () => {
    const onRespond = vi.fn()
    renderWithIntl(
      <QuestionDialog request={question("r-3", "?")} onRespond={onRespond} />
    )
    const textarea = screen.getByPlaceholderText("Type your answer...")
    fireEvent.change(textarea, { target: { value: "   hello world   " } })
    fireEvent.click(screen.getByRole("button", { name: /Send/i }))
    expect(onRespond).toHaveBeenCalledTimes(1)
    expect(onRespond).toHaveBeenCalledWith({
      type: "answers",
      answers: [{ question_id: "r-3-q", labels: ["hello world"] }],
    })
  })

  it("declines when the user skips", () => {
    const onRespond = vi.fn()
    renderWithIntl(
      <QuestionDialog request={question("r-4", "?")} onRespond={onRespond} />
    )
    fireEvent.click(screen.getByRole("button", { name: "Skip" }))
    expect(onRespond).toHaveBeenCalledWith({ type: "decline" })
  })

  it("locks while the answer is out and keeps the text when it fails", async () => {
    let reject: (reason: unknown) => void = () => {}
    const onRespond = vi.fn<(answer: RequestAnswer) => Promise<unknown>>(
      () =>
        new Promise((_res, rej) => {
          reject = rej
        })
    )
    renderWithIntl(
      <QuestionDialog request={question("r-5", "?")} onRespond={onRespond} />
    )
    const textarea = screen.getByPlaceholderText(
      "Type your answer..."
    ) as HTMLTextAreaElement
    fireEvent.change(textarea, { target: { value: "draft" } })
    fireEvent.click(screen.getByRole("button", { name: /Send/i }))
    expect(screen.getByRole("button", { name: "Skip" })).toBeDisabled()
    expect(textarea.readOnly).toBe(true)

    await act(async () => reject(new Error("offline")))
    expect(screen.getByRole("alert")).toBeInTheDocument()
    expect(textarea.value).toBe("draft")
    expect(screen.getByRole("button", { name: "Skip" })).not.toBeDisabled()
  })

  it("resets the answer when another request takes its place", () => {
    // A stale draft must not bleed into the next question.
    const { rerender } = renderWithIntl(
      <QuestionDialog
        request={question("r-a", "First?")}
        onRespond={() => {}}
      />
    )
    const textarea = screen.getByPlaceholderText(
      "Type your answer..."
    ) as HTMLTextAreaElement
    fireEvent.change(textarea, { target: { value: "draft answer" } })
    expect(textarea.value).toBe("draft answer")

    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <QuestionDialog
          request={question("r-b", "Second?")}
          onRespond={() => {}}
        />
      </NextIntlClientProvider>
    )
    const refreshed = screen.getByPlaceholderText(
      "Type your answer..."
    ) as HTMLTextAreaElement
    expect(refreshed.value).toBe("")
  })
})
