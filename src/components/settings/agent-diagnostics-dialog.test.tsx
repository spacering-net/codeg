import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { AgentDiagnosticsDialog } from "./agent-diagnostics-dialog"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import { acpEnvDiagnostics } from "@/lib/api"
import {
  getAgentDiagnostics,
  refreshAgentReadiness,
  runAgentUpdateInTerminal,
  type AgentDiagnostics,
  type CliCandidate,
} from "@/lib/api/agent-readiness"
import { copyTextToClipboard } from "@/lib/utils"
import type { AgentDiagnosticsReport, AgentType } from "@/lib/types"

// next-intl: return the key so we can assert on verdict.<code> / button keys.
vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

const toastSuccess = vi.fn()
vi.mock("sonner", () => ({
  toast: { success: (m: string) => toastSuccess(m), error: vi.fn() },
}))

vi.mock("@/lib/api", () => ({
  acpEnvDiagnostics: vi.fn(),
}))

vi.mock("@/lib/api/agent-readiness", () => ({
  getAgentDiagnostics: vi.fn(),
  refreshAgentReadiness: vi.fn(),
  runAgentUpdateInTerminal: vi.fn(),
}))

// The real view needs xterm; what matters is which PTY it shows and that its
// exit is reported.
vi.mock("@/components/terminal/terminal-view", () => ({
  TerminalView: ({
    terminalId,
    keybarVisible,
    onProcessExited,
  }: {
    terminalId: string
    keybarVisible?: boolean
    onProcessExited?: (terminalId: string) => void
  }) => (
    <div
      data-testid="terminal-view"
      data-terminal-id={terminalId}
      data-keybar={String(keybarVisible)}
    >
      <button type="button" onClick={() => onProcessExited?.(terminalId)}>
        Exit terminal
      </button>
    </div>
  ),
}))

// Keep cn() real; only stub the clipboard write.
vi.mock("@/lib/utils", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/utils")>()),
  copyTextToClipboard: vi.fn().mockResolvedValue(true),
}))

const REPORT: AgentDiagnosticsReport = {
  generated_at: "2026-07-22 10:00:00 +0800",
  agent_type: "codex" as AgentType,
  verdict: {
    level: "fail",
    code: "user_prefix_not_on_path",
    summary: "Installed into the fallback prefix.",
  },
  sections: [
    {
      title: "Node / npm",
      checks: [
        {
          label: "node",
          value: "v20.11.1 (/usr/bin/node)",
          status: "ok",
          hint: null,
        },
        {
          label: "codex-acp (resolve_npx_command)",
          value: "NOT RESOLVED",
          status: "fail",
          hint: "the new-session page checks this",
        },
      ],
    },
  ],
  plain_text:
    "===== Codeg environment diagnostics =====\nverdict [user_prefix_not_on_path]",
}

const CANDIDATES: CliCandidate[] = [
  {
    path: "/usr/local/bin/codex",
    version: "0.171.0",
    origin: "path",
    verdict: "used",
  },
  {
    path: "/opt/homebrew/bin/codex",
    version: "0.150.0",
    origin: "login_shell",
    verdict: "too_old",
  },
  {
    path: "/home/me/.nvm/versions/node/v22/bin/codex",
    version: null,
    origin: "version_manager",
    verdict: "unreadable_version",
    detail: "codex: error while loading shared libraries",
  },
  {
    path: "/data/agent-runtimes/codex/0.170.0/codex",
    version: "0.170.0",
    origin: "managed",
    verdict: "superseded",
  },
  // Values from a newer backend read as the generic labels.
  {
    path: "/nix/var/nix/profiles/default/bin/codex",
    origin: "nix_profile",
    verdict: "quarantined",
  } as unknown as CliCandidate,
]

const UPDATE_COMMAND = "npm install -g @openai/codex@latest"
const INSTALL_LOG = "downloading codex\nerror: checksum mismatch"

function diagnostics(extra: Partial<AgentDiagnostics> = {}): AgentDiagnostics {
  return { instance: "codex", candidates: CANDIDATES, ...extra }
}

beforeEach(() => {
  vi.mocked(acpEnvDiagnostics).mockResolvedValue(REPORT)
  vi.mocked(getAgentDiagnostics).mockResolvedValue(diagnostics())
  vi.mocked(refreshAgentReadiness).mockResolvedValue([])
  vi.mocked(runAgentUpdateInTerminal).mockResolvedValue({
    terminalId: "agent-update-codex",
  })
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
})

describe("AgentDiagnosticsDialog", () => {
  it("runs on open and renders the verdict and check rows", async () => {
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
      />
    )

    // Localized verdict via code (mock echoes the key).
    expect(
      await screen.findByText("verdict.user_prefix_not_on_path")
    ).toBeTruthy()
    // Structured check rows render label + value.
    expect(screen.getByText("codex-acp (resolve_npx_command)")).toBeTruthy()
    expect(screen.getByText("NOT RESOLVED")).toBeTruthy()
    // Probe was invoked with the target agent.
    expect(vi.mocked(acpEnvDiagnostics)).toHaveBeenCalledWith(
      "codex",
      undefined
    )
  })

  it("asks about the conversation it is opened from", async () => {
    vi.mocked(acpEnvDiagnostics).mockResolvedValue({
      ...REPORT,
      sections: [
        {
          title: "This conversation",
          checks: [
            {
              label: "CLI error output, last lines",
              value: "retrying\nout of memory",
              status: "info",
              hint: null,
            },
          ],
        },
        ...REPORT.sections,
      ],
    })
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
        connectionId="conn-1"
      />
    )

    expect(await screen.findByText("This conversation")).toBeTruthy()
    expect(vi.mocked(acpEnvDiagnostics)).toHaveBeenCalledWith("codex", "conn-1")
    // Each line of the output stands on its own.
    expect(screen.getByText(/out of memory/)).toHaveClass("whitespace-pre-wrap")
  })

  it("shows why it could not be read when a command answers an object", async () => {
    vi.mocked(acpEnvDiagnostics).mockRejectedValue({
      code: "task_execution_failed",
      message: "the shell did not answer",
    })
    render(<AgentDiagnosticsDialog open onOpenChange={() => {}} />)
    expect(await screen.findByText(/the shell did not answer/)).toBeTruthy()
  })

  it("copies the backend plain_text blob and toasts", async () => {
    const user = userEvent.setup()

    render(<AgentDiagnosticsDialog open onOpenChange={() => {}} />)

    await screen.findByText("verdict.user_prefix_not_on_path")
    await user.click(screen.getByText("copyAll"))

    expect(vi.mocked(copyTextToClipboard)).toHaveBeenCalledWith(
      REPORT.plain_text
    )
    expect(toastSuccess).toHaveBeenCalledWith("copied")
  })

  it("lists no binaries for the base environment report", async () => {
    render(<AgentDiagnosticsDialog open onOpenChange={() => {}} />)
    await screen.findByText("verdict.user_prefix_not_on_path")
    expect(vi.mocked(getAgentDiagnostics)).not.toHaveBeenCalled()
    expect(screen.queryByText("diagnostics.title")).toBeNull()
  })
})

describe("AgentDiagnosticsDialog binaries", () => {
  it("lists every candidate in detection order with why", async () => {
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
      />
    )
    const list = await screen.findByRole("list", {
      name: "diagnostics.listLabel",
    })
    // The agent type's default instance.
    expect(vi.mocked(getAgentDiagnostics)).toHaveBeenCalledWith("codex")

    const rows = within(list).getAllByRole("listitem")
    const paths = rows.map((row) => row.querySelector("code")?.textContent)
    expect(paths).toEqual(CANDIDATES.map((c) => c.path))
    // The one in use is marked.
    expect(rows[0]).toHaveAttribute("aria-current", "true")
    expect(rows[0]).toHaveTextContent("diagnostics.verdict.used")
    expect(rows[0]).toHaveTextContent("0.171.0")
    expect(rows[0]).toHaveTextContent("diagnostics.origin.path")
    expect(rows[1]).not.toHaveAttribute("aria-current")
    expect(rows[1]).toHaveTextContent("diagnostics.verdict.too_old")
    expect(rows[1]).toHaveTextContent("diagnostics.origin.login_shell")
    expect(rows[2]).toHaveTextContent("diagnostics.verdict.unreadable_version")
    expect(rows[2]).toHaveTextContent("diagnostics.noVersion")
    expect(rows[2]).toHaveTextContent(
      "codex: error while loading shared libraries"
    )
    expect(rows[3]).toHaveTextContent("diagnostics.verdict.superseded")
    expect(rows[3]).toHaveTextContent("diagnostics.origin.managed")
    expect(rows[4]).toHaveTextContent("diagnostics.verdict.unknown")
    expect(rows[4]).toHaveTextContent("diagnostics.origin.unknown")
  })

  it("uses the instance it is given", async () => {
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        instance="codex@work"
      />
    )
    await screen.findByRole("list", { name: "diagnostics.listLabel" })
    expect(vi.mocked(getAgentDiagnostics)).toHaveBeenCalledWith("codex@work")
    // The environment report is about the instance's agent.
    expect(vi.mocked(acpEnvDiagnostics)).toHaveBeenCalledWith(
      "codex",
      undefined
    )
  })

  it("says when no binary was found", async () => {
    vi.mocked(getAgentDiagnostics).mockResolvedValue(
      diagnostics({ candidates: [] })
    )
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
      />
    )
    expect(await screen.findByText("diagnostics.empty")).toBeTruthy()
  })

  it("says why the binaries couldn't be listed", async () => {
    vi.mocked(getAgentDiagnostics).mockRejectedValue(new Error("timed out"))
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
      />
    )
    expect(await screen.findByText("diagnostics.loadFailed")).toBeTruthy()
  })

  it("looks again on Run again", async () => {
    const user = userEvent.setup()
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
      />
    )
    await screen.findByRole("list", { name: "diagnostics.listLabel" })
    await user.click(screen.getByText("rerun"))
    await waitFor(() =>
      expect(vi.mocked(getAgentDiagnostics)).toHaveBeenCalledTimes(2)
    )
    expect(vi.mocked(acpEnvDiagnostics)).toHaveBeenCalledTimes(2)
  })

  it("copies the last install's log", async () => {
    const user = userEvent.setup()
    vi.mocked(getAgentDiagnostics).mockResolvedValue(
      diagnostics({ lastInstallLog: INSTALL_LOG })
    )
    render(
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
      />
    )
    expect(await screen.findByText("diagnostics.lastInstallLog")).toBeTruthy()
    expect(screen.getByText(/error: checksum mismatch/)).toBeTruthy()
    await user.click(screen.getByRole("button", { name: "copyLog" }))
    expect(vi.mocked(copyTextToClipboard)).toHaveBeenCalledWith(INSTALL_LOG)
  })
})

describe("AgentDiagnosticsDialog update mine", () => {
  function renderWithUpdate(phone = false) {
    vi.mocked(getAgentDiagnostics).mockResolvedValue(
      diagnostics({ updateCommand: UPDATE_COMMAND })
    )
    const dialog = (
      <AgentDiagnosticsDialog
        open
        onOpenChange={() => {}}
        agentType={"codex" as AgentType}
      />
    )
    const node = phone ? <MobileUiProvider>{dialog}</MobileUiProvider> : dialog
    return render(node)
  }

  it("shows the command and copies it", async () => {
    const user = userEvent.setup()
    renderWithUpdate()
    expect(await screen.findByText(UPDATE_COMMAND)).toBeTruthy()
    await user.click(screen.getByRole("button", { name: "copyCommand" }))
    expect(vi.mocked(copyTextToClipboard)).toHaveBeenCalledWith(UPDATE_COMMAND)
  })

  it("runs it in a terminal, then looks again once it exits", async () => {
    const user = userEvent.setup()
    renderWithUpdate()
    await user.click(
      await screen.findByRole("button", { name: "diagnostics.updateMine.run" })
    )
    expect(vi.mocked(runAgentUpdateInTerminal)).toHaveBeenCalledWith("codex")
    const terminal = await screen.findByTestId("terminal-view")
    expect(terminal).toHaveAttribute("data-terminal-id", "agent-update-codex")
    expect(terminal).toHaveAttribute("data-keybar", "false")
    expect(vi.mocked(refreshAgentReadiness)).not.toHaveBeenCalled()

    await user.click(screen.getByRole("button", { name: "Exit terminal" }))
    expect(vi.mocked(refreshAgentReadiness)).toHaveBeenCalledWith("codex")
    // Then the list is read again, with whatever version the update left.
    await waitFor(() =>
      expect(vi.mocked(getAgentDiagnostics)).toHaveBeenCalledTimes(2)
    )
    // A second exit report from the same run isn't a second update.
    await user.click(screen.getByRole("button", { name: "Exit terminal" }))
    expect(vi.mocked(refreshAgentReadiness)).toHaveBeenCalledTimes(1)
  })

  it("says why the terminal couldn't be opened", async () => {
    const user = userEvent.setup()
    vi.mocked(runAgentUpdateInTerminal).mockRejectedValue(new Error("no pty"))
    renderWithUpdate()
    await user.click(
      await screen.findByRole("button", { name: "diagnostics.updateMine.run" })
    )
    expect(
      await screen.findByText("diagnostics.updateMine.startFailed")
    ).toBeTruthy()
    expect(screen.queryByTestId("terminal-view")).toBeNull()
  })

  // The phone UI (`/mobile`) shows the same dialog; its terminal gets the
  // key bar an on-screen keyboard lacks.
  it("gives the terminal its key bar on the phone UI", async () => {
    const user = userEvent.setup()
    renderWithUpdate(true)
    await user.click(
      await screen.findByRole("button", { name: "diagnostics.updateMine.run" })
    )
    expect(await screen.findByTestId("terminal-view")).toHaveAttribute(
      "data-keybar",
      "true"
    )
  })
})
