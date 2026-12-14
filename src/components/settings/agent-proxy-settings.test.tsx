import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { expect, it, vi } from "vitest"
import { AgentProxySettingsPanel } from "./agent-proxy-settings"
import messages from "@/i18n/messages/en.json"
import { acpGetAgentProxy, acpUpdateAgentProxy } from "@/lib/api"

vi.mock("@/lib/api", () => ({
  acpGetAgentProxy: vi.fn(),
  acpUpdateAgentProxy: vi.fn(),
}))

it("saves the remote SOCKS5 URL for just this agent and retains it on disable", async () => {
  vi.mocked(acpGetAgentProxy).mockResolvedValue({
    enabled: false,
    proxy_url: null,
  })
  vi.mocked(acpUpdateAgentProxy).mockImplementation(
    async (_agentType, settings) => settings
  )
  render(
    <NextIntlClientProvider locale="en" messages={messages}>
      <AgentProxySettingsPanel agentType="gemini" />
    </NextIntlClientProvider>
  )

  const toggle = await screen.findByRole("switch", {
    name: "Use an agent proxy",
  })
  const save = screen.getByRole("button", { name: "Save" })
  fireEvent.click(toggle)
  fireEvent.click(save)
  expect(await screen.findByRole("alert")).toBeInTheDocument()
  expect(acpUpdateAgentProxy).not.toHaveBeenCalled()

  const url = "socks5://proxy.example.com:1080"
  const address = screen.getByLabelText("Proxy address")
  expect(address).toHaveAttribute("type", "password")
  fireEvent.change(address, { target: { value: url } })
  fireEvent.click(save)
  await waitFor(() => expect(save).toBeDisabled())
  expect(acpUpdateAgentProxy).toHaveBeenNthCalledWith(1, "gemini", {
    enabled: true,
    proxy_url: url,
  })
  fireEvent.click(toggle)
  fireEvent.click(save)
  await waitFor(() => expect(save).toBeDisabled())
  expect(acpUpdateAgentProxy).toHaveBeenNthCalledWith(2, "gemini", {
    enabled: false,
    proxy_url: url,
  })
})
