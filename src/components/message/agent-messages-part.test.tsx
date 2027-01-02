import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { SessionViewerHostContext } from "@/components/message/session-viewer-host-context"
import { TurnAgentProvider } from "@/components/message/turn-agent-context"
import enMessages from "@/i18n/messages/en.json"
import { parseAgentMessages } from "@/lib/agent-messages"
import type { CollabTree } from "@/lib/collab"
import {
  collabAgentFixture,
  collabTreeFixture,
} from "@/lib/collab-test-fixtures"
import { AgentMessagesPart } from "./agent-messages-part"

const collab = vi.hoisted(() => ({ tree: null as CollabTree | null }))
vi.mock("@/hooks/use-collab-tree", () => ({
  useCollabSelect: (
    _id: number,
    select: (tree: CollabTree | null) => unknown
  ) => select(collab.tree),
}))

const open = vi.fn()

function draw(text: string) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SessionViewerHostContext.Provider value={{ open }}>
        <TurnAgentProvider value={{ agentType: "codex", conversationId: 1 }}>
          <AgentMessagesPart
            part={{
              type: "agent-messages",
              deliveryId: "cd-1",
              messages: parseAgentMessages(text),
            }}
          />
        </TurnAgentProvider>
      </SessionViewerHostContext.Provider>
    </NextIntlClientProvider>
  )
}

const cards = () => screen.getAllByTestId("agent-message")

beforeEach(() => {
  open.mockClear()
  collab.tree = collabTreeFixture([collabAgentFixture({ title: "Login" })])
})

describe("AgentMessagesPart", () => {
  it("draws each message in turn, with who it is from", () => {
    draw(
      '<codeg-report session_id="7" title="Login" status="failed" directory="/work/app-login" branch="agent/login-7">\n' +
        "(Nobody answered this within 10 minutes, so it was refused: Run `ls`)\n" +
        "No **access**.\n</codeg-report>\n\n" +
        "<user-answer>\nWhich port? 8080.\n</user-answer>"
    )
    const [report, answer] = cards()
    expect(report).toHaveTextContent("Report from Login")
    expect(within(report).getByText("failed")).toBeInTheDocument()
    expect(report).toHaveTextContent("agent/login-7 · /work/app-login")
    expect(report).toHaveTextContent("approved it in time: Run `ls`")
    // Its words as Markdown.
    expect(within(report).getByText("access").textContent).toBe("access")
    expect(answer).toHaveTextContent("Your answer")
    expect(answer).toHaveTextContent("Which port? 8080.")
  })

  it("leads into the conversation it is from, called as it is now", () => {
    draw('<codeg-message session_id="7" title="Old">\nHi.\n</codeg-message>')
    fireEvent.click(screen.getByRole("button", { name: "Login" }))
    expect(open).toHaveBeenCalledExactlyOnceWith({
      kind: "collab",
      conversationId: 7,
    })
  })

  it("has no way into one that was deleted", () => {
    collab.tree = collabTreeFixture([
      collabAgentFixture({ title: "Login", deleted: true }),
    ])
    draw('<codeg-notice session_id="7">\nIt was deleted.\n</codeg-notice>')
    expect(cards()[0]).toHaveTextContent("About Login")
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("calls one that is in no tree here what the message does", () => {
    draw(
      '<codeg-message session_id="1" title="Refactor" relation="parent">\nGo on.\n</codeg-message>'
    )
    expect(cards()[0]).toHaveTextContent("Message from Refactor")
    expect(screen.queryByRole("button")).toBeNull()
  })
})
