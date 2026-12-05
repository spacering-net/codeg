import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import messages from "@/i18n/messages/en.json"
import type { AutoHandoffSettings } from "@/lib/api"

const h = vi.hoisted(() => ({
  getSettings: vi.fn(),
  setSettings: vi.fn(),
  listAgents: vi.fn(),
  subscribe: vi.fn(async () => () => {}),
  success: vi.fn(),
  error: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  getAutoHandoffSettings: h.getSettings,
  setAutoHandoffSettings: h.setSettings,
  acpListAgents: h.listAgents,
}))
vi.mock("@/lib/platform", () => ({
  subscribe: h.subscribe,
}))
vi.mock("sonner", () => ({
  toast: { success: h.success, error: h.error },
}))
vi.mock("@/components/agent-icon", () => ({ AgentIcon: () => null }))

import { AutoHandoffSettingsSection } from "./auto-handoff-settings"

function mount() {
  return render(
    <NextIntlClientProvider locale="en" messages={messages}>
      <AutoHandoffSettingsSection />
    </NextIntlClientProvider>
  )
}

describe("AutoHandoffSettingsSection", () => {
  beforeEach(() => {
    vi.clearAllMocks()
    const initial: AutoHandoffSettings = {
      enabled: false,
      fallbackAgents: [],
      minRemainingPercent: 5,
      maxConsecutiveHandoffs: 4,
    }
    h.getSettings.mockResolvedValue(initial)
    h.setSettings.mockImplementation(async (next: AutoHandoffSettings) => next)
    h.listAgents.mockResolvedValue([
      {
        agent_type: "claude_code",
        name: "Claude Code",
        enabled: true,
        named_accounts: [{ id: "a1", name: "Work" }],
      },
      {
        agent_type: "codex",
        name: "Codex CLI",
        enabled: true,
      },
      {
        agent_type: "antigravity",
        name: "Google Antigravity",
        enabled: true,
      },
      {
        agent_type: "open_claw",
        name: "OpenClaw",
        enabled: true,
      },
    ])
  })

  it("loads settings, enables auto-handoff, adds ordered fallbacks, and saves", async () => {
    mount()

    const toggle = await screen.findByRole("switch")
    await waitFor(() => expect(toggle).not.toBeDisabled())
    expect(toggle).toHaveAttribute("data-state", "unchecked")

    // OpenClaw must not be offered as a fallback target.
    expect(screen.queryByRole("button", { name: "OpenClaw" })).toBeNull()

    fireEvent.click(toggle)
    fireEvent.click(await screen.findByRole("button", { name: "Codex CLI" }))
    fireEvent.click(
      await screen.findByRole("button", { name: "Google Antigravity" })
    )

    fireEvent.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() =>
      expect(h.setSettings).toHaveBeenCalledWith({
        enabled: true,
        fallbackAgents: ["codex", "antigravity"],
        minRemainingPercent: 5,
        maxConsecutiveHandoffs: 4,
      })
    )
    expect(h.success).toHaveBeenCalled()
  })
})
