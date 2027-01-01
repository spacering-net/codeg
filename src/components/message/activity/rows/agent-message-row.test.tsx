import { fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { AdaptedContentPart } from "@/lib/adapters/ai-elements-adapter"
import { parseAgentMessages } from "@/lib/agent-messages"
import { CompletedTurnContent } from "../../completed-turn-content"
import { resetDisclosureStore } from "../disclosure-store"

const rows = () => [
  ...document.querySelectorAll<HTMLElement>('li[data-step-key^="agents:"]'),
]

function draw(delivery: string) {
  const parts: AdaptedContentPart[] = [
    { type: "text", text: "It is on it." },
    {
      type: "agent-messages",
      deliveryId: "cd-1",
      messages: parseAgentMessages(delivery),
    },
    { type: "text", text: "All is well." },
  ]
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <CompletedTurnContent parts={parts} completed currentRound />
    </NextIntlClientProvider>
  )
}

beforeEach(resetDisclosureStore)

describe("AgentMessageRow", () => {
  it("has a line for each message, and all of it in the panel", () => {
    draw(
      '<agent-report from="ui" agent_type="codex" status="completed">\n' +
        "Built the **page**.\n\nNothing else.\n</agent-report>\n\n" +
        '<agent-report from="docs" agent_type="codex" status="failed">\n' +
        "No access.\n</agent-report>"
    )
    const [ui, docs] = rows()
    expect(ui).toHaveTextContent("Report from ui")
    expect(within(ui!).getByText("Built the page.")).toBeInTheDocument()
    expect(ui).not.toHaveTextContent("Nothing else.")
    expect(within(docs!).getByText("failed")).toBeInTheDocument()
    expect(docs).toHaveAttribute("data-status", "failed")

    fireEvent.click(ui!.querySelector(":scope > button")!)
    expect(ui).toHaveTextContent("Nothing else.")
  })

  it("is a step on the way: the answer is what follows it", () => {
    draw("<user-answer>\nWhich port? 8080.\n</user-answer>")
    expect(rows()[0]).toHaveTextContent("Your answer")
    const answer = screen.getByText("All is well.")
    expect(answer.closest("ol")).toBeNull()
    expect(screen.getByText("It is on it.").closest("ol")).not.toBeNull()
  })
})
