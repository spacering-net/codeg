import { act, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { resetAgentInstancesForTest } from "@/components/agents/instance-picker/use-agent-instances"
import enMessages from "@/i18n/messages/en.json"

import { TaskConversationSelection } from "./task-conversation-selection"

const accounts = vi.hoisted(() => ({ listAgentInstances: vi.fn() }))
vi.mock("@/lib/api/agent-instances", () => accounts)
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: () => Promise.resolve(() => {}),
  onTransportReconnect: () => null,
}))
vi.mock("./use-open-task-conversation", () => ({
  useOpenTaskConversation: () => vi.fn(),
}))

async function show(agentInstance: string) {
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
  await waitFor(() => expect(accounts.listAgentInstances).toHaveBeenCalled())
  await act(async () => {})
}

beforeEach(() => {
  resetAgentInstancesForTest()
  accounts.listAgentInstances.mockReset().mockResolvedValue([
    { id: "codex", name: "Codex", enabled: true },
    { id: "codex@work", name: "Work", enabled: true },
  ])
})

describe("TaskConversationSelection account", () => {
  it("names the added account the conversation runs on, by its name", async () => {
    await show("codex@work")
    expect(screen.getByText("Codex")).toBeInTheDocument()
    expect(screen.getByText("Work")).toBeInTheDocument()
    expect(document.body.textContent).not.toContain("codex@work")
  })

  it("names the agent alone on its default account", async () => {
    await show("codex")
    expect(screen.getAllByText("Codex")).toHaveLength(1)
    expect(screen.queryByText("Work")).toBeNull()
  })

  it("says so when the account was removed", async () => {
    await show("codex@gone")
    expect(screen.getByText("Removed account")).toBeInTheDocument()
  })
})
