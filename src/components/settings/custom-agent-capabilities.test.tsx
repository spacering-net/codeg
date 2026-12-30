import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { CustomAgentInfo } from "@/lib/api"

const mocks = vi.hoisted(() => ({ list: vi.fn(), patch: vi.fn() }))

vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  acpListCustomAgents: mocks.list,
  acpPatchCustomAgent: mocks.patch,
}))
vi.mock("sonner", () => ({ toast: { error: vi.fn() } }))

import {
  CustomAgentClientCapabilities,
  CustomAgentMcpToggle,
} from "./custom-agent-capabilities"

const FORM = "elicitation.form"

const DROID = {
  registryId: "factory-droid",
  supportsMcp: true,
  clientCapabilities: { "session.notices": false },
  clientCapabilityDefaults: {
    [FORM]: true,
    "session.notices": true,
    "session.compaction": false,
    "session.configOptions.boolean": false,
    "session.tokenUsage": true,
    "session.promptSuggestions": true,
  },
} as unknown as CustomAgentInfo

const labels = enMessages.AcpAgentSettings

function select(name: string) {
  return screen.findByRole("combobox", { name })
}

function renderIn(node: React.ReactNode) {
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {node}
    </NextIntlClientProvider>
  )
}

async function pick(trigger: HTMLElement, option: string) {
  const user = userEvent.setup()
  await user.click(trigger)
  await user.click(await screen.findByRole("option", { name: option }))
}

describe("custom agent declarations", () => {
  beforeEach(() => {
    mocks.list.mockReset().mockResolvedValue([DROID])
    mocks.patch.mockReset().mockResolvedValue(undefined)
    // Radix Select asks for these; jsdom has neither.
    Element.prototype.hasPointerCapture = () => false
    Element.prototype.scrollIntoView = () => {}
  })

  it("lists every capability, and what automatic does for this agent", async () => {
    renderIn(<CustomAgentClientCapabilities registryId="factory-droid" />)
    expect(await select(labels.clientCapabilityFormLabel)).toHaveTextContent(
      labels.clientCapabilityAutoOn
    )
    expect(
      await select(labels.clientCapabilityCompactionLabel)
    ).toHaveTextContent(labels.clientCapabilityAutoOff)
    expect(await select(labels.clientCapabilityNoticesLabel)).toHaveTextContent(
      labels.clientCapabilityOff
    )
    expect(screen.getAllByRole("combobox")).toHaveLength(
      Object.keys(DROID.clientCapabilityDefaults).length
    )
    for (const key of Object.keys(DROID.clientCapabilityDefaults)) {
      expect(screen.getByText(key)).toBeInTheDocument()
    }
  })

  it("saves only the choice that changed, null for automatic", async () => {
    renderIn(<CustomAgentClientCapabilities registryId="factory-droid" />)
    const form = await select(labels.clientCapabilityFormLabel)

    await pick(form, labels.clientCapabilityOff)
    expect(mocks.patch).toHaveBeenCalledWith("factory-droid", {
      clientCapabilities: { [FORM]: false },
    })
    await waitFor(() => expect(form).toBeEnabled())

    await pick(form, labels.clientCapabilityAutoOn)
    expect(mocks.patch).toHaveBeenLastCalledWith("factory-droid", {
      clientCapabilities: { [FORM]: null },
    })
    await waitFor(() =>
      expect(form).toHaveTextContent(labels.clientCapabilityAutoOn)
    )
  })

  it("goes back to what is stored when the save fails", async () => {
    mocks.patch.mockRejectedValue(new Error("nope"))
    renderIn(<CustomAgentClientCapabilities registryId="factory-droid" />)
    const form = await select(labels.clientCapabilityFormLabel)
    await pick(form, labels.clientCapabilityOff)
    await waitFor(() =>
      expect(form).toHaveTextContent(labels.clientCapabilityAutoOn)
    )
  })

  it("saves the MCP switch on its own", async () => {
    renderIn(<CustomAgentMcpToggle registryId="factory-droid" />)
    await userEvent
      .setup()
      .click(await screen.findByRole("switch", { name: /MCP/ }))
    expect(mocks.patch).toHaveBeenCalledWith("factory-droid", {
      supportsMcp: false,
    })
  })
})
