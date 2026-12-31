import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { SessionViewerHostContext } from "@/components/message/session-viewer-host-context"
import { TurnAgentProvider } from "@/components/message/turn-agent-context"
import enMessages from "@/i18n/messages/en.json"
import { parseAgentMessages } from "@/lib/agent-messages"
import type { CollabMessage, CollabTree } from "@/lib/collab"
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

const delivered = (over: Partial<CollabMessage> = {}): CollabMessage => ({
  id: 1,
  from_id: 7,
  to_id: 1,
  kind: "message",
  run_id: null,
  state: "delivered",
  dropped: null,
  channel: "turn",
  delivery_id: "cd-1",
  ...over,
})

const cards = () => screen.getAllByTestId("agent-message")

beforeEach(() => {
  open.mockClear()
  collab.tree = collabTreeFixture([collabAgentFixture({ name: "ui" })], {
    messages: [delivered()],
  })
})

describe("AgentMessagesPart", () => {
  it("draws each message in turn, with who it is from", () => {
    draw(
      '<agent-report from="ui" agent_type="codex" status="failed">\n' +
        "(Nobody approved this in time, so it was refused: Run `ls`)\n" +
        "No **access**.\n</agent-report>\n\n" +
        "<user-answer>\nWhich port? 8080.\n</user-answer>"
    )
    const [report, answer] = cards()
    expect(report).toHaveTextContent("Report from ui")
    expect(within(report).getByText("failed")).toBeInTheDocument()
    expect(report).toHaveTextContent("approved it in time: Run `ls`")
    // Its words as Markdown.
    expect(within(report).getByText("access").textContent).toBe("access")
    expect(answer).toHaveTextContent("Your answer")
    expect(answer).toHaveTextContent("Which port? 8080.")
  })

  it("leads into the conversation of the agent", () => {
    draw('<agent-message from="ui">\nHi.\n</agent-message>')
    fireEvent.click(screen.getByRole("button", { name: "ui" }))
    expect(open).toHaveBeenCalledExactlyOnceWith({
      kind: "collab",
      conversationId: 7,
    })
  })

  it("only names one whose delivery doesn't say which agent it is", () => {
    collab.tree = collabTreeFixture([collabAgentFixture({ name: "ui" })], {
      messages: [delivered({ kind: "notice", from_id: null })],
    })
    draw('<agent-notice about="ui">\nIt was deleted.\n</agent-notice>')
    expect(cards()[0]).toHaveTextContent("ui")
    expect(screen.queryByRole("button", { name: "ui" })).toBeNull()
  })

  it("finds the agent by the delivery when its name is another's now", () => {
    collab.tree = collabTreeFixture(
      [
        collabAgentFixture({ conversation_id: 7, name: "ui", deleted: true }),
        collabAgentFixture({ conversation_id: 8, name: "ui" }),
      ],
      { messages: [delivered()] }
    )
    draw('<agent-message from="ui">\nHi.\n</agent-message>')
    // It was deleted: nowhere to go.
    expect(screen.queryByRole("button", { name: "ui" })).toBeNull()
    expect(cards()[0]).toHaveTextContent("Message from ui")
  })

  it("names the conversation that started this one", () => {
    collab.tree = collabTreeFixture([collabAgentFixture()], {
      messages: [delivered({ from_id: 1, to_id: 7 })],
    })
    draw('<agent-message from="parent">\nGo on.\n</agent-message>')
    expect(cards()[0]).toHaveTextContent("Message from Main conversation")
    expect(screen.queryByRole("button")).toBeNull()
  })
})
