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
      '<codeg-report session_id="7" title="Build it" status="completed">\n' +
        "Built the **page**.\n\nNothing else.\n</codeg-report>\n\n" +
        '<codeg-report session_id="8" status="failed">\n' +
        "No access.\n</codeg-report>"
    )
    const [ui, docs] = rows()
    expect(ui).toHaveTextContent("Report from Build it")
    expect(within(ui!).getByText("Built the page.")).toBeInTheDocument()
    expect(ui).not.toHaveTextContent("Nothing else.")
    // One without a title goes by its number.
    expect(docs).toHaveTextContent("Report from Conversation #8")
    expect(within(docs!).getByText("failed")).toBeInTheDocument()
    expect(docs).toHaveAttribute("data-status", "failed")

    fireEvent.click(ui!.querySelector(":scope > button")!)
    expect(ui).toHaveTextContent("Nothing else.")
  })

  it("says a notice is about this conversation when it names no other", () => {
    draw("<codeg-notice>\nA report is still due.\n</codeg-notice>")
    expect(rows()[0]).toHaveTextContent(
      "About this conversationA report is still due."
    )
  })

  it("is a step on the way: the answer is what follows it", () => {
    draw("<user-answer>\nWhich port? 8080.\n</user-answer>")
    expect(rows()[0]).toHaveTextContent("Your answer")
    const answer = screen.getByText("All is well.")
    expect(answer.closest("ol")).toBeNull()
    expect(screen.getByText("It is on it.").closest("ol")).not.toBeNull()
  })
})
