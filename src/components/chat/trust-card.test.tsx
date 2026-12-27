import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import zhMessages from "@/i18n/messages/zh-CN.json"
import type { AgentRequest, RequestAnswer } from "@/lib/agent-contract"

import { trustRequestFixture } from "./__fixtures__/agent-contract"
import { RequestCard } from "./connection-blocking-prompts"
import { isTrustRequest, TrustCard } from "./trust-card"
import { decorPartOf } from "@/lib/theme-decor/test-parts"

vi.mock("@/components/ai-elements/message", () => ({
  MessageResponse: ({ children }: { children: string }) => (
    <div data-testid="markdown-response">{children}</div>
  ),
}))

function renderEn(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

const FOLDER = trustRequestFixture("workspace_trust")
const HOOKS = trustRequestFixture("hooks")

const buttons = () =>
  screen
    .getAllByRole("button")
    .map((button) => button.textContent)
    .filter(Boolean)

describe("TrustCard", () => {
  it("shows the folder, what it would run, and the agent's own options in order", () => {
    const onRespond = vi.fn()
    renderEn(
      <TrustCard request={FOLDER} onRespond={onRespond} agentType="codex" />
    )
    const card = screen.getByRole("group", { name: "Trust this folder?" })
    expect(decorPartOf(card, "notice")).not.toBeNull()
    expect(screen.getByText(/kept in Codex's own settings/)).toBeInTheDocument()
    expect(screen.getByText("/work/app")).toBeInTheDocument()
    expect(screen.getByText(".codex/config.toml")).toBeInTheDocument()
    expect(screen.getByTestId("markdown-response")).toHaveTextContent(
      "Codex will load this folder's config and run its hooks."
    )
    // The agent offers no rejection of its own: the card adds one.
    expect(buttons()).toEqual([
      "Trust and continue",
      "Open restricted",
      "Decline",
    ])
    fireEvent.click(screen.getByRole("button", { name: "Open restricted" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "untrusted",
    })
  })

  it("speaks the user's language, and answers with the agent's own id", () => {
    const onRespond = vi.fn()
    render(
      <NextIntlClientProvider locale="zh-CN" messages={zhMessages}>
        <TrustCard request={FOLDER} onRespond={onRespond} agentType="codex" />
      </NextIntlClientProvider>
    )
    expect(
      screen.getByRole("group", { name: "信任此文件夹？" })
    ).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "受限打开" }))
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: "untrusted",
    })
  })

  it("answers a hooks request with the option picked", () => {
    const onRespond = vi.fn()
    renderEn(
      <TrustCard request={HOOKS} onRespond={onRespond} agentType="codex" />
    )
    expect(screen.getByText("Hooks that would run:")).toBeInTheDocument()
    for (const entry of HOOKS.entries ?? []) {
      expect(screen.getByText(entry)).toBeInTheDocument()
    }
    const [first] = HOOKS.options
    fireEvent.click(
      screen.getByRole("button", { name: new RegExp(`^${first.label}`) })
    )
    expect(onRespond).toHaveBeenCalledWith({
      type: "option",
      option_id: first.option_id,
    })
  })

  it("shows what an option does, and adds no decline beside the agent's own", () => {
    renderEn(
      <TrustCard
        request={{
          ...FOLDER,
          options: [
            {
              option_id: "session",
              label: "Trust for now",
              description: "Asks again next time",
              intent: { action: "allow", scope: "session" },
            },
            {
              option_id: "no",
              label: "No, exit",
              intent: { action: "reject", scope: "once" },
            },
          ],
        }}
        onRespond={vi.fn()}
      />
    )
    expect(screen.getByText("Asks again next time")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Decline" })).toBeNull()
  })

  it("holds its buttons while the answer is out, and says when it failed", async () => {
    let fail: (reason: unknown) => void = () => {}
    const onRespond = vi.fn<(answer: RequestAnswer) => Promise<unknown>>(
      () =>
        new Promise((_resolve, reject) => {
          fail = reject
        })
    )
    renderEn(<TrustCard request={FOLDER} onRespond={onRespond} />)
    const decline = screen.getByRole("button", { name: "Decline" })
    fireEvent.click(decline)
    expect(onRespond).toHaveBeenCalledWith({ type: "decline" })
    expect(
      screen.getByRole("button", { name: "Trust and continue" })
    ).toBeDisabled()
    await act(async () => fail(new Error("offline")))
    expect(screen.getByRole("alert")).toBeInTheDocument()
    expect(decline).toBeEnabled()
  })
})

describe("RequestCard", () => {
  const card = (request: AgentRequest) =>
    renderEn(
      <RequestCard
        request={request}
        conversationId={null}
        onRespond={vi.fn()}
        agentType="codex"
      />
    )

  it("gives trust and hooks their card, and a tool the permission card", () => {
    const { unmount } = card(FOLDER)
    expect(screen.getByTestId("trust-card")).toBeInTheDocument()
    unmount()
    const hooks = card(HOOKS)
    expect(screen.getByTestId("trust-card")).toBeInTheDocument()
    hooks.unmount()
    const tool: AgentRequest = { ...FOLDER, subject: "tool" }
    expect(isTrustRequest(tool)).toBe(false)
    card(tool)
    expect(screen.queryByTestId("trust-card")).toBeNull()
    expect(
      screen.getByRole("group", { name: "Trust this folder?" })
    ).toBeInTheDocument()
  })
})
