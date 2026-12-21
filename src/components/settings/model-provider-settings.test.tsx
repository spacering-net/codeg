import { render, screen } from "@testing-library/react"
import type { ReactNode } from "react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  listModelProviders: vi.fn(),
  deleteModelProvider: vi.fn(),
  listProviderModels: vi.fn(),
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() },
}))

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import { listModelProviders } from "@/lib/api"
import type { ModelProviderInfo } from "@/lib/types"

import { ModelProviderSettings } from "./model-provider-settings"

const RELAY: ModelProviderInfo = {
  id: 1,
  name: "Relay",
  api_key: "sk-relay",
  api_key_masked: "sk-…lay",
  endpoints: [
    { protocol: "anthropic_messages", baseUrl: "https://relay.example/claude" },
  ],
  models: [],
  preset_id: null,
  bound_agents: [],
  created_at: "",
  updated_at: "",
}

function renderWith(node: ReactNode, mobile: boolean) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {mobile ? <MobileUiProvider>{node}</MobileUiProvider> : node}
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(listModelProviders).mockResolvedValue([RELAY])
})

describe("ModelProviderSettings", () => {
  for (const mobile of [false, true]) {
    it(`lists the providers in ${mobile ? "the phone UI" : "the desktop"}`, async () => {
      renderWith(<ModelProviderSettings />, mobile)
      expect(await screen.findByText("Relay")).toBeInTheDocument()
      expect(
        screen.getByRole("combobox", { name: "Filter by message format" })
      ).toBeInTheDocument()
      expect(
        screen.getByRole("button", { name: "Add Provider" })
      ).toBeInTheDocument()
      expect(screen.getByText("Anthropic Messages")).toBeInTheDocument()
    })
  }

  it("spells an endpoint's URL out beside its format, not only on hover", async () => {
    renderWith(<ModelProviderSettings />, true)
    // Shown by CSS where the screen is narrow or touched; in the page always.
    expect(
      await screen.findByText("https://relay.example/claude")
    ).toBeInTheDocument()
  })
})
