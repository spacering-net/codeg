import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

import { RequestFormCard } from "./request-form-card"
import enMessages from "@/i18n/messages/en.json"
import type { RequestAnswer } from "@/lib/agent-contract"
import type { FormRequest, UrlRequest } from "@/lib/permission-request"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

const h = vi.hoisted(() => ({
  openInSystemBrowser: vi.fn<(url: string) => Promise<void>>(async () => {}),
}))

vi.mock("@/components/ai-elements/message", () => ({
  MessageResponse: ({ children }: { children: string }) => (
    <div data-testid="markdown-response">{children}</div>
  ),
}))
vi.mock("@/lib/link-open", () => ({
  openInSystemBrowser: h.openInSystemBrowser,
}))
vi.mock("@/stores/conversation-runtime/store", () => ({
  useConversationRuntimeStore: (select: (state: unknown) => unknown) =>
    select({}),
}))
vi.mock("@/stores/conversation-runtime/selectors", () => ({
  selectTranscriptItem: () => null,
}))

afterEach(() => {
  vi.clearAllMocks()
})

function renderCard(
  request: FormRequest | UrlRequest,
  onRespond: (answer: RequestAnswer) => void | Promise<unknown> = vi.fn()
) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <RequestFormCard request={request} onRespond={onRespond} />
    </NextIntlClientProvider>
  )
  return onRespond
}

function form(overrides: Partial<FormRequest> = {}): FormRequest {
  return {
    request_id: "req-form",
    response_route: "live",
    type: "form",
    message: "The server needs your project details.",
    fields: [
      { key: "name", type: "text", title: "Project name", required: true },
      {
        key: "replicas",
        type: "number",
        title: "Replicas",
        integer: true,
        minimum: 1,
        maximum: 5,
      },
      { key: "public", type: "boolean", title: "Public", default: false },
    ],
    ...overrides,
  }
}

function url(target = "https://example.com/authorize"): UrlRequest {
  return {
    request_id: "req-url",
    response_route: "live",
    type: "url",
    server: "github",
    message: "Sign in to continue.",
    url: target,
  }
}

describe("RequestFormCard — form", () => {
  it("names the server asking and shows its message", () => {
    renderCard(form({ server: "linear" }))
    const title = screen.getByText("linear needs some details")
    expect(decorPartOf(title, "notice")).not.toBeNull()
    expect(screen.getByTestId("markdown-response")).toHaveTextContent(
      "The server needs your project details."
    )
  })

  it("submits the values typed, as numbers and booleans where asked", () => {
    const onRespond = renderCard(form())
    fireEvent.change(screen.getByLabelText(/^Project name/), {
      target: { value: "api" },
    })
    fireEvent.change(screen.getByLabelText("Replicas"), {
      target: { value: "3" },
    })
    fireEvent.click(screen.getByRole("checkbox"))
    fireEvent.click(screen.getByRole("button", { name: "Submit" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "form",
      values: { name: "api", replicas: 3, public: true },
    })
  })

  it("says what is wrong and sends nothing until it is fixed", () => {
    const onRespond = renderCard(form())
    fireEvent.change(screen.getByLabelText("Replicas"), {
      target: { value: "9" },
    })
    fireEvent.click(screen.getByRole("button", { name: "Submit" }))
    expect(onRespond).not.toHaveBeenCalled()
    expect(screen.getByText("Required")).toBeInTheDocument()
    expect(screen.getByText("At most 5")).toBeInTheDocument()

    // Editing a field clears its error.
    fireEvent.change(screen.getByLabelText(/^Project name/), {
      target: { value: "api" },
    })
    expect(screen.queryByText("Required")).not.toBeInTheDocument()
  })

  it("answers a choice and a multi-choice field with their values", () => {
    const onRespond = renderCard(
      form({
        fields: [
          {
            key: "region",
            type: "choice",
            title: "Region",
            choices: [
              { value: "eu", title: "Europe" },
              { value: "us", title: "United States" },
            ],
          },
          {
            key: "features",
            type: "choices",
            title: "Features",
            choices: [{ value: "logs" }, { value: "metrics" }],
          },
        ],
      })
    )
    fireEvent.click(screen.getByRole("radio", { name: "Europe" }))
    fireEvent.click(screen.getByRole("checkbox", { name: "metrics" }))
    fireEvent.click(screen.getByRole("button", { name: "Submit" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "form",
      values: { region: "eu", features: ["metrics"] },
    })
  })

  it("can always be declined", () => {
    const onRespond = renderCard(form())
    fireEvent.click(screen.getByRole("button", { name: "Decline" }))
    expect(onRespond).toHaveBeenCalledWith({ type: "decline" })
  })

  it("locks while the answer is out and says so when it fails", async () => {
    let reject: (reason: unknown) => void = () => {}
    const onRespond = vi.fn<(answer: RequestAnswer) => Promise<unknown>>(
      () =>
        new Promise((_res, rej) => {
          reject = rej
        })
    )
    renderCard(form({ fields: [] }), onRespond)
    fireEvent.click(screen.getByRole("button", { name: "Submit" }))
    expect(screen.getByRole("button", { name: "Submit" })).toBeDisabled()
    expect(screen.getByRole("button", { name: "Decline" })).toBeDisabled()

    await act(async () => reject(new Error("offline")))
    expect(
      screen.getByText("The answer didn't go through. Try again.")
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Submit" })).not.toBeDisabled()
  })
})

describe("RequestFormCard — url", () => {
  it("opens a web page in the browser, then answers Done with accept", () => {
    const onRespond = renderCard(url())
    const title = screen.getByText("github asks you to open a link")
    expect(decorPartOf(title, "notice")).not.toBeNull()
    expect(
      screen.getByText("https://example.com/authorize")
    ).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Open link" }))
    expect(h.openInSystemBrowser).toHaveBeenCalledWith(
      "https://example.com/authorize"
    )
    // Opening the page is not an answer.
    expect(onRespond).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole("button", { name: "Done" }))
    expect(onRespond).toHaveBeenCalledWith({ type: "accept" })
  })

  it("declines on Cancel", () => {
    const onRespond = renderCard(url())
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }))
    expect(onRespond).toHaveBeenCalledWith({ type: "decline" })
  })

  it("shows, and doesn't open, a link that isn't a web page", () => {
    renderCard(url("file:///etc/passwd"))
    expect(screen.getByText("file:///etc/passwd")).toBeInTheDocument()
    expect(
      screen.getByText("This link can't be opened from here.")
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("button", { name: "Open link" })
    ).not.toBeInTheDocument()
  })
})
