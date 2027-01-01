import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const stopCollabAgent = vi.hoisted(() => vi.fn(async () => {}))
vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  stopCollabAgent,
}))

import { SessionViewerHostContext } from "@/components/message/session-viewer-host-context"
import enMessages from "@/i18n/messages/en.json"
import type { CollabAgent } from "@/lib/collab"
import { collabAgentFixture as agent } from "@/lib/collab-test-fixtures"

import { SubAgentOverlay } from "./sub-agent-overlay"

const open = vi.fn()

function renderOverlay(agents: CollabAgent[]) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SessionViewerHostContext.Provider value={{ open }}>
        <SubAgentOverlay agents={agents} />
      </SessionViewerHostContext.Provider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  open.mockReset()
  stopCollabAgent.mockClear()
})

describe("SubAgentOverlay", () => {
  it("draws nothing for a conversation that started none", () => {
    const { container } = renderOverlay([])
    expect(container).toBeEmptyDOMElement()
  })

  it("opens from its chip into a row per agent, those done included", () => {
    renderOverlay([
      agent({ conversation_id: 7, name: "tests", status: "running" }),
      agent({
        conversation_id: 8,
        name: "review",
        title: "Read the change",
        status: "completed",
      }),
    ])
    expect(screen.queryByText("tests")).not.toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Sub-agents 2" }))
    const rows = screen.getAllByTestId("collab-agent-row")
    expect(rows).toHaveLength(2)
    expect(rows[0]).toHaveTextContent("running")
    expect(rows[1]).toHaveTextContent("done")
    // The agent, its name, and what it is for: its title, else its task.
    expect(rows[0]).toHaveTextContent(/Codex·tests.*Fix the failing tests/)
    expect(rows[1]).toHaveTextContent(/Codex·review.*Read the change/)
  })

  it("opens an agent's conversation, and stops the one with work left", () => {
    renderOverlay([
      agent({ conversation_id: 7, name: "tests", status: "waiting_for_user" }),
      agent({ conversation_id: 8, name: "review", status: "completed" }),
    ])
    fireEvent.click(screen.getByRole("button", { name: "Sub-agents 2" }))
    const [waiting, done] = screen.getAllByTestId("collab-agent-row")

    fireEvent.click(within(done).getByRole("button"))
    expect(open).toHaveBeenCalledWith({ kind: "collab", conversationId: 8 })

    fireEvent.click(within(waiting).getByRole("button", { name: "Stop tests" }))
    expect(stopCollabAgent).toHaveBeenCalledExactlyOnceWith(7)
  })
})
