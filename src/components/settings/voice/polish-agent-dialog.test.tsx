import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { AcpAgentInfo, AgentOptionsSnapshot } from "@/lib/types"

const api = vi.hoisted(() => ({ describeAgentOptions: vi.fn() }))
vi.mock("@/lib/api", () => api)
vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn().mockResolvedValue([]),
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [
      {
        agent_type: "open_code",
        name: "open_code",
        enabled: true,
        available: true,
        sort_order: 0,
      } as AcpAgentInfo,
    ],
    fresh: true,
    refresh: () => {},
  }),
}))

vi.setConfig({ testTimeout: 20_000 })

import enMessages from "@/i18n/messages/en.json"
import { __resetAgentOptionsCacheForTests } from "@/components/automations/use-agent-options"

import { PolishAgentDialog } from "./polish-agent-dialog"

const model = (id: string) => ({ value: id, name: id, description: null })

beforeEach(() => {
  __resetAgentOptionsCacheForTests()
  api.describeAgentOptions.mockReset().mockImplementation(
    async (
      _agent: string,
      _dir: string | null,
      cfg: { model?: string } | null
    ): Promise<AgentOptionsSnapshot> => ({
      modes: null,
      config_options: [
        {
          id: "model",
          name: "Model",
          description: null,
          category: "model",
          kind: {
            type: "select",
            current_value: cfg?.model ?? "big",
            options: [model("big"), model("small")],
            groups: [],
          },
        },
      ],
      available_commands: [],
      unapplied_config_ids: [],
    })
  )
})

describe("PolishAgentDialog", () => {
  it("hands over an agent only with its model picked", async () => {
    const user = userEvent.setup()
    const onPick = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <PolishAgentDialog saved={null} onPick={onPick} onClose={() => {}} />
      </NextIntlClientProvider>
    )
    const save = screen.getByRole("button", { name: "Save" })
    await user.click(save)
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Select an agent to see its options."
    )
    expect(onPick).not.toHaveBeenCalled()

    const pick = async (option: string | RegExp) => {
      const list = await screen.findByRole("listbox")
      await user.click(within(list).getByRole("option", { name: option }))
    }
    // The agent picker is the only one until its options are read.
    await user.click(screen.getByRole("combobox"))
    await pick(/OpenCode/)
    await user.click(await screen.findByRole("combobox", { name: "Model" }))
    await pick("small")

    await waitFor(async () => {
      await user.click(save)
      expect(onPick).toHaveBeenCalled()
    })
    expect(onPick.mock.calls[0][0]).toMatchObject({
      agent_type: "open_code",
      agent_instance: null,
      agent_options: { mode_id: null, config_values: { model: "small" } },
      label_snapshot: {
        options: [{ id: "model", value_label: "small" }],
      },
    })
  })
})
