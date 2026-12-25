import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { resetAgentInstancesForTest } from "@/components/agents/instance-picker/use-agent-instances"
import { NoticePart } from "@/components/message/transcript-line-parts"
import { TurnAgentProvider } from "@/components/message/turn-agent-context"
import enMessages from "@/i18n/messages/en.json"
import type { AdaptedNoticePart } from "@/lib/adapters/ai-elements-adapter"
import { parseItem } from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import { switchConversationInstance } from "@/lib/api/conversation-move"

import { account, contractFixture } from "./__fixtures__/agent-contract"
import { resetStartFresh } from "./history-unreadable"

vi.mock("@/lib/api/agent-instances", () => ({ listAgentInstances: vi.fn() }))
vi.mock("@/lib/api/conversation-move", () => ({
  switchConversationInstance: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))

const switchInstance = vi.mocked(switchConversationInstance)

/** The notice as the backend writes it. */
function notice(params?: Record<string, string>): AdaptedNoticePart {
  const item = parseItem(contractFixture("item.notice_history_unreadable"))
  if (item?.type !== "notice") throw new Error("not a notice")
  return {
    type: "notice",
    severity: item.severity,
    text: item.text,
    detail: null,
    code: item.code ?? null,
    params: params ?? item.params ?? null,
  }
}

function renderNotice(
  part: AdaptedNoticePart,
  conversationId: number | null = 812
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <TurnAgentProvider value={{ agentType: "codex", conversationId }}>
        <NoticePart part={part} />
      </TurnAgentProvider>
    </NextIntlClientProvider>
  )
}

const button = () =>
  screen.queryByRole("button", { name: "Start a new session here" })

beforeEach(() => {
  resetAgentInstancesForTest()
  resetStartFresh()
  switchInstance.mockReset()
  vi.mocked(listAgentInstances).mockResolvedValue([
    account("codex", "Codex"),
    account("codex@backup", "Backup"),
  ])
})

describe("the notice of an account that can't read the history", () => {
  it("starts a new session there, for the turn that failed", async () => {
    switchInstance.mockResolvedValue({
      method: "fresh_with_handoff",
      pending: true,
      withdrawn_requests: 0,
    })
    const { unmount } = renderNotice(notice())
    expect(
      await screen.findByText(/^Backup can't read this conversation's history/)
    ).toBeInTheDocument()

    fireEvent.click(button()!)
    expect(await screen.findByRole("status")).toHaveTextContent(
      "A new session is set up here."
    )
    expect(switchInstance).toHaveBeenCalledExactlyOnceWith({
      conversation_id: 812,
      instance_id: "codex@backup",
      action: { type: "start_fresh", turn_id: "turn-5", attempt: 1 },
    })
    expect(button()).toBeNull()

    // Scrolled away and back: it isn't offered again.
    unmount()
    renderNotice(notice())
    expect(button()).toBeNull()
  })

  it("says so once the conversation has gone on", async () => {
    switchInstance.mockRejectedValue({ type: "stale" })
    renderNotice(notice())
    fireEvent.click(button()!)
    expect(await screen.findByRole("status")).toHaveTextContent(
      "The conversation has gone on since"
    )
    expect(button()).toBeNull()
  })

  it("can be tried again after it failed", async () => {
    switchInstance.mockRejectedValue({ type: "failed", message: "no space" })
    renderNotice(notice())
    fireEvent.click(button()!)
    expect(await screen.findByRole("alert")).toHaveTextContent("no space")
    fireEvent.click(button()!)
    await waitFor(() => expect(switchInstance).toHaveBeenCalledTimes(2))
  })

  it("offers nothing when the new session is set up already", async () => {
    renderNotice(notice({ instance: "codex@backup", fresh_ready: "true" }))
    expect(
      await screen.findByText(/^Backup.*send your message again/)
    ).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("offers nothing where the conversation isn't known", () => {
    renderNotice(notice(), null)
    expect(screen.queryByRole("button")).toBeNull()
  })
})
