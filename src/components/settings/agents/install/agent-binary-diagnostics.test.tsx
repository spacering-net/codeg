/**
 * "Update mine" in the diagnostics: "Run in terminal" waits while the
 * terminal it opened is still running, so a second update can't race the
 * first, and comes back once that terminal exits.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  getAgentDiagnostics,
  refreshAgentReadiness,
  runAgentUpdateInTerminal,
} from "@/lib/api/agent-readiness"

import { AgentBinaryDiagnostics } from "./agent-binary-diagnostics"

vi.mock("@/lib/api/agent-readiness", () => ({
  getAgentDiagnostics: vi.fn(),
  refreshAgentReadiness: vi.fn(),
  runAgentUpdateInTerminal: vi.fn(),
}))

// The real view needs xterm; what matters here is that its exit is reported.
vi.mock("@/components/terminal/terminal-view", () => ({
  TerminalView: ({ onProcessExited }: { onProcessExited?: () => void }) => (
    <button type="button" onClick={() => onProcessExited?.()}>
      Exit terminal
    </button>
  ),
}))

const UPDATE_COMMAND = "npm install -g @openai/codex@latest"
const RUN = enMessages.AgentInstall.diagnostics.updateMine.run

function renderDiagnostics() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <AgentBinaryDiagnostics instance="codex" />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  vi.mocked(getAgentDiagnostics).mockResolvedValue({
    instance: "codex",
    candidates: [],
    updateCommand: UPDATE_COMMAND,
  })
  vi.mocked(refreshAgentReadiness).mockResolvedValue([])
  vi.mocked(runAgentUpdateInTerminal).mockResolvedValue({
    terminalId: "agent-update-codex",
  })
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
})

describe("AgentBinaryDiagnostics update mine", () => {
  it("waits for the running terminal before it runs the update again", async () => {
    const user = userEvent.setup()
    renderDiagnostics()
    const run = await screen.findByRole("button", { name: RUN })
    expect(run).toBeEnabled()

    await user.click(run)
    await screen.findByRole("button", { name: "Exit terminal" })
    // The terminal is running the update: no second one beside it.
    expect(screen.getByRole("button", { name: RUN })).toBeDisabled()
    expect(runAgentUpdateInTerminal).toHaveBeenCalledTimes(1)

    await user.click(screen.getByRole("button", { name: "Exit terminal" }))
    await waitFor(() =>
      expect(screen.getByRole("button", { name: RUN })).toBeEnabled()
    )
    expect(refreshAgentReadiness).toHaveBeenCalledWith("codex")

    // Done: it can run again.
    await user.click(screen.getByRole("button", { name: RUN }))
    await waitFor(() =>
      expect(runAgentUpdateInTerminal).toHaveBeenCalledTimes(2)
    )
  })
})
