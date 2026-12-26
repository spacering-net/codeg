import { act, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import { listSources } from "@/lib/api/sources"
import { resetSourcesForTest } from "@/stores/sources-store"

import { TaskConversationSelection } from "./task-conversation-selection"

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("./use-open-task-conversation", () => ({
  useOpenTaskConversation: () => vi.fn(),
}))

async function show(agentInstance: string | null) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <TaskConversationSelection
        taskId={1}
        selection={{
          conversation_id: 5,
          folder_id: 1,
          agent_type: "codex",
          agent_instance: agentInstance,
          config_values: {},
          legacy: false,
          replaces_conversation: false,
        }}
      />
    </NextIntlClientProvider>
  )
  await waitFor(() => expect(listSources).toHaveBeenCalled())
  await act(async () => {})
}

beforeEach(() => {
  resetSourcesForTest()
  vi.mocked(listSources)
    .mockReset()
    .mockResolvedValue([
      testSources("codex", [
        testSource("codex"),
        testSource("codex@work", "Work"),
      ]),
    ])
})

describe("TaskConversationSelection source", () => {
  it("names the source the conversation is on", async () => {
    await show("codex@work")
    expect(screen.getByText("Codex")).toBeInTheDocument()
    expect(screen.getByText("Work")).toBeInTheDocument()
    expect(document.body.textContent).not.toContain("codex@work")
  })

  it("names the agent's own settings when no source is recorded", async () => {
    await show(null)
    expect(screen.getByText("Its own settings")).toBeInTheDocument()
  })

  it("names the agent alone while it has one source", async () => {
    vi.mocked(listSources).mockResolvedValue([
      testSources("codex", [testSource("codex")]),
    ])
    await show("codex")
    expect(screen.getByText("Codex")).toBeInTheDocument()
    expect(screen.queryByText("Its own settings")).toBeNull()
  })
})
