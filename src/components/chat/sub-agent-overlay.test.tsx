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
      agent({ conversation_id: 7, title: "", status: "running" }),
      agent({
        conversation_id: 8,
        title: "Read the change",
        agent_type: "claude_code",
        status: "completed",
      }),
    ])
    expect(screen.queryByText("Read the change")).not.toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: "Sub-agents 2" }))
    const rows = screen.getAllByTestId("collab-agent-row")
    expect(rows).toHaveLength(2)
    expect(rows[0]).toHaveTextContent("running")
    expect(rows[1]).toHaveTextContent("done")
    // What it is for, its title or else its task, and who it is.
    expect(rows[0]).toHaveTextContent(/Fix the failing tests.*Codex/)
    expect(rows[1]).toHaveTextContent(/Read the change.*Claude Code/)
  })

  it("opens an agent's conversation, and stops the one with work left", () => {
    renderOverlay([
      agent({ conversation_id: 7, title: "tests", status: "waiting_for_user" }),
      agent({ conversation_id: 8, title: "review", status: "completed" }),
    ])
    fireEvent.click(screen.getByRole("button", { name: "Sub-agents 2" }))
    const [waiting, done] = screen.getAllByTestId("collab-agent-row")

    fireEvent.click(within(done).getByRole("button"))
    expect(open).toHaveBeenCalledWith({ kind: "collab", conversationId: 8 })

    fireEvent.click(within(waiting).getByRole("button", { name: "Stop tests" }))
    expect(stopCollabAgent).toHaveBeenCalledExactlyOnceWith(7)
  })
})
