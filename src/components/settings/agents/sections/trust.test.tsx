import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { InstanceSummary, TrustRecord } from "@/lib/agent-contract"
import { listAgentInstances } from "@/lib/api/agent-instances"
import { listTrustRecords, revokeTrustRecord } from "@/lib/api/agent-trust"
import type { AgentType } from "@/lib/types"

import { AgentTrustSection } from "./trust"

vi.mock("@/lib/api/agent-instances", () => ({
  listAgentInstances: vi.fn(),
}))

vi.mock("@/lib/api/agent-trust", () => ({
  listTrustRecords: vi.fn(),
  revokeTrustRecord: vi.fn(),
}))

const CLAUDE: InstanceSummary = { id: "claude_code", name: "Claude Code" }
const CLAUDE_WORK: InstanceSummary = {
  id: "claude_code@work",
  name: "Work",
  account_mode: "separate_folder",
}
const CODEX: InstanceSummary = { id: "codex", name: "Codex" }
const GEMINI: InstanceSummary = { id: "gemini", name: "Gemini CLI" }

const FOLDER: TrustRecord = {
  path: "/projects/app",
  subject: "workspace_trust",
  value: "trusted",
}
const SERVER: TrustRecord = {
  path: "/projects/app",
  subject: "mcp_servers",
  value: "enabled",
  detail: "github",
}
const WORK_FOLDER: TrustRecord = {
  path: "/projects/work",
  subject: "workspace_trust",
  value: "trusted",
}
const CODEX_HOOK: TrustRecord = {
  path: "/projects/app",
  subject: "hooks",
  value: "sha256:3f2a9c",
  detail: "pre-commit",
}

/** What `listTrustRecords` answers, per instance. */
let records: Record<string, TrustRecord[]> = {}

beforeEach(() => {
  vi.resetAllMocks()
  records = {}
  vi.mocked(listTrustRecords).mockImplementation(
    async (instance) => records[instance] ?? []
  )
  vi.mocked(revokeTrustRecord).mockResolvedValue(undefined)
})

function wrap(node: ReactNode, phone = false): ReactNode {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {phone ? <MobileUiProvider>{node}</MobileUiProvider> : node}
    </NextIntlClientProvider>
  )
}

function renderSection(kind: AgentType, phone = false) {
  return render(wrap(<AgentTrustSection kind={kind} />, phone))
}

function never<T>(): Promise<T> {
  return new Promise<T>(() => {})
}

describe("AgentTrustSection", () => {
  it("lists each account's records, the default account first", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([
      CLAUDE_WORK,
      CODEX,
      CLAUDE,
    ])
    records = {
      claude_code: [FOLDER, SERVER],
      "claude_code@work": [WORK_FOLDER],
      codex: [CODEX_HOOK],
    }
    renderSection("claude_code")

    const lists = await screen.findAllByRole("list")
    expect(lists.map((list) => list.getAttribute("aria-label"))).toEqual([
      "Claude Code",
      "Work",
    ])
    // With more than one account, each list says whose it is.
    expect(
      screen.getByRole("heading", { name: "Claude Code" })
    ).toBeInTheDocument()
    expect(screen.getByRole("heading", { name: "Work" })).toBeInTheDocument()

    const mine = within(lists[0]).getAllByRole("listitem")
    expect(mine).toHaveLength(2)
    expect(within(mine[0]).getByText("/projects/app")).toBeInTheDocument()
    expect(within(mine[0]).getByText("Folder")).toBeInTheDocument()
    expect(within(mine[0]).getByText("trusted")).toBeInTheDocument()
    // Which server, and the value as the CLI stored it.
    expect(within(mine[1]).getByText("MCP servers")).toBeInTheDocument()
    expect(within(mine[1]).getByText("github")).toBeInTheDocument()
    expect(within(mine[1]).getByText("enabled")).toBeInTheDocument()

    const work = within(lists[1]).getAllByRole("listitem")
    expect(work).toHaveLength(1)
    expect(within(work[0]).getByText("/projects/work")).toBeInTheDocument()

    // Only this kind's accounts are read.
    expect(listTrustRecords).toHaveBeenCalledTimes(2)
    expect(listTrustRecords).toHaveBeenCalledWith("claude_code")
    expect(listTrustRecords).toHaveBeenCalledWith("claude_code@work")
    expect(screen.queryByText("pre-commit")).toBeNull()
  })

  it("names no account when the kind has only one", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([CODEX])
    records = { codex: [CODEX_HOOK] }
    renderSection("codex")

    const list = await screen.findByRole("list", { name: "Codex" })
    expect(within(list).getByText("Hooks")).toBeInTheDocument()
    expect(within(list).getByText("pre-commit")).toBeInTheDocument()
    expect(within(list).getByText("sha256:3f2a9c")).toBeInTheDocument()
    expect(screen.queryByRole("heading")).toBeNull()
  })

  it("shows an account with nothing saved beside one that has records", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([CLAUDE, CLAUDE_WORK])
    records = { "claude_code@work": [WORK_FOLDER] }
    renderSection("claude_code")

    expect(await screen.findByRole("list", { name: "Work" })).toBeVisible()
    expect(screen.getByText("No saved trust.")).toBeInTheDocument()
    expect(screen.queryByRole("list", { name: "Claude Code" })).toBeNull()
  })

  it("revokes a record only once the user confirms", async () => {
    const user = userEvent.setup()
    vi.mocked(listAgentInstances).mockResolvedValue([CLAUDE])
    records = { claude_code: [FOLDER, SERVER] }
    renderSection("claude_code")

    await user.click(
      await screen.findByRole("button", {
        name: "Revoke /projects/app (MCP servers)",
      })
    )
    let dialog = await screen.findByRole("alertdialog")
    expect(
      within(dialog).getByText(
        "Claude Code forgets your answer for /projects/app and asks again the next time it needs one."
      )
    ).toBeInTheDocument()

    // Cancel: nothing is revoked and the row stays.
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }))
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(revokeTrustRecord).not.toHaveBeenCalled()
    expect(screen.getAllByRole("listitem")).toHaveLength(2)

    // Confirm: that record (and only it) is revoked and leaves the list.
    await user.click(
      screen.getByRole("button", { name: "Revoke /projects/app (MCP servers)" })
    )
    dialog = await screen.findByRole("alertdialog")
    await user.click(within(dialog).getByRole("button", { name: "Revoke" }))

    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(revokeTrustRecord).toHaveBeenCalledTimes(1)
    expect(revokeTrustRecord).toHaveBeenCalledWith("claude_code", SERVER)
    const left = screen.getAllByRole("listitem")
    expect(left).toHaveLength(1)
    expect(within(left[0]).getByText("Folder")).toBeInTheDocument()
  })

  it("revokes from the account the record belongs to", async () => {
    const user = userEvent.setup()
    vi.mocked(listAgentInstances).mockResolvedValue([CLAUDE, CLAUDE_WORK])
    records = { claude_code: [FOLDER], "claude_code@work": [WORK_FOLDER] }
    renderSection("claude_code")

    await user.click(
      await screen.findByRole("button", {
        name: "Revoke /projects/work (Folder)",
      })
    )
    await user.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", {
        name: "Revoke",
      })
    )

    await waitFor(() =>
      expect(revokeTrustRecord).toHaveBeenCalledWith(
        "claude_code@work",
        WORK_FOLDER
      )
    )
    await waitFor(() =>
      expect(screen.getByText("No saved trust.")).toBeInTheDocument()
    )
    const kept = screen.getByRole("list", { name: "Claude Code" })
    expect(within(kept).getByText("/projects/app")).toBeInTheDocument()
  })

  it("keeps the confirmation open with the reason when a revoke fails", async () => {
    const user = userEvent.setup()
    vi.mocked(listAgentInstances).mockResolvedValue([CLAUDE])
    vi.mocked(revokeTrustRecord).mockRejectedValue(
      new Error("settings file is read-only")
    )
    records = { claude_code: [FOLDER] }
    renderSection("claude_code")

    await user.click(
      await screen.findByRole("button", {
        name: "Revoke /projects/app (Folder)",
      })
    )
    const dialog = await screen.findByRole("alertdialog")
    await user.click(within(dialog).getByRole("button", { name: "Revoke" }))

    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "Couldn't revoke: settings file is read-only"
    )
    expect(screen.getByRole("alertdialog")).toBeInTheDocument()

    await user.click(within(dialog).getByRole("button", { name: "Cancel" }))
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull())
    expect(screen.getAllByRole("listitem")).toHaveLength(1)
  })

  it("says the agent asks when a CLI with its own trust has nothing saved", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([CLAUDE, CLAUDE_WORK])
    renderSection("claude_code")

    expect(
      await screen.findByText(
        "No saved trust yet. Claude Code asks the first time it opens a folder that needs trusting, and keeps your answer in its own settings."
      )
    ).toBeInTheDocument()
    expect(screen.queryByRole("list")).toBeNull()
    expect(
      screen.queryByText("Claude Code doesn't keep trust records of its own.")
    ).toBeNull()
  })

  it("says the same for a kind with no accounts listed", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([CLAUDE])
    renderSection("pi")

    expect(
      await screen.findByText(/^No saved trust yet\. Pi asks the first time/)
    ).toBeInTheDocument()
    expect(listTrustRecords).not.toHaveBeenCalled()
  })

  it("gives an ACP agent with nothing saved a one-line note", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([GEMINI])
    renderSection("gemini")

    expect(
      await screen.findByText(
        "Gemini CLI doesn't keep trust records of its own."
      )
    ).toBeInTheDocument()
    expect(screen.queryByText(/^No saved trust yet/)).toBeNull()
    expect(screen.queryByRole("list")).toBeNull()
  })

  it("still lists what an ACP agent's account does report", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([GEMINI])
    records = { gemini: [FOLDER] }
    renderSection("gemini")

    const list = await screen.findByRole("list", { name: "Gemini CLI" })
    expect(within(list).getByText("/projects/app")).toBeInTheDocument()
    expect(
      screen.queryByText("Gemini CLI doesn't keep trust records of its own.")
    ).toBeNull()
  })

  it("shows why the accounts couldn't be read, and tries again", async () => {
    const user = userEvent.setup()
    vi.mocked(listAgentInstances)
      .mockRejectedValueOnce(new Error("database is locked"))
      .mockResolvedValueOnce([CLAUDE])
    records = { claude_code: [FOLDER] }
    renderSection("claude_code")

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't read the accounts: database is locked"
    )
    expect(screen.queryByRole("list")).toBeNull()

    await user.click(screen.getByRole("button", { name: "Try again" }))
    expect(
      await screen.findByRole("list", { name: "Claude Code" })
    ).toBeInTheDocument()
    expect(screen.queryByRole("alert")).toBeNull()
    expect(listAgentInstances).toHaveBeenCalledTimes(2)
  })

  it("shows one account's read failure without hiding the others", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([CLAUDE, CLAUDE_WORK])
    vi.mocked(listTrustRecords).mockImplementation(async (instance) => {
      if (instance === "claude_code@work") throw new Error("permission denied")
      return [FOLDER]
    })
    renderSection("claude_code")

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't read this account's trust records: permission denied"
    )
    expect(
      screen.getByRole("list", { name: "Claude Code" })
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Try again" })).toBeVisible()
  })

  it("shows the read in progress", () => {
    vi.mocked(listAgentInstances).mockReturnValue(never())
    renderSection("claude_code")

    expect(screen.getByRole("status")).toHaveTextContent("Reading saved trust…")
  })

  it("drops a read made for the agent it no longer shows", async () => {
    let answerClaude: (instances: InstanceSummary[]) => void = () => {}
    const claudeRead = new Promise<InstanceSummary[]>((resolve) => {
      answerClaude = resolve
    })
    vi.mocked(listAgentInstances)
      .mockReturnValueOnce(claudeRead)
      .mockResolvedValue([CLAUDE, CODEX])
    records = { claude_code: [FOLDER], codex: [CODEX_HOOK] }
    const view = renderSection("claude_code")

    view.rerender(wrap(<AgentTrustSection kind="codex" />))
    expect(
      await screen.findByRole("list", { name: "Codex" })
    ).toBeInTheDocument()

    await act(async () => {
      answerClaude([CLAUDE, CODEX])
    })
    expect(screen.queryByRole("list", { name: "Claude Code" })).toBeNull()
    expect(screen.getByRole("list", { name: "Codex" })).toBeInTheDocument()
  })
})

/**
 * The phone's Settings tab shows the same section inline in the agent's
 * detail: nothing is left out and nothing opens a level of its own.
 */
describe("AgentTrustSection in the phone UI", () => {
  it("lists and revokes inline under MobileUiProvider", async () => {
    const user = userEvent.setup()
    vi.mocked(listAgentInstances).mockResolvedValue([CODEX])
    records = { codex: [CODEX_HOOK] }
    renderSection("codex", true)

    const list = await screen.findByRole("list", { name: "Codex" })
    expect(within(list).getByText("/projects/app")).toBeInTheDocument()
    expect(within(list).getByText("Hooks")).toBeInTheDocument()
    expect(screen.queryByRole("link")).toBeNull()

    await user.click(
      within(list).getByRole("button", { name: "Revoke /projects/app (Hooks)" })
    )
    await user.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", {
        name: "Revoke",
      })
    )
    await waitFor(() =>
      expect(revokeTrustRecord).toHaveBeenCalledWith("codex", CODEX_HOOK)
    )
  })

  it("shows the empty state under MobileUiProvider", async () => {
    vi.mocked(listAgentInstances).mockResolvedValue([CODEX])
    renderSection("codex", true)

    expect(
      await screen.findByText(/^No saved trust yet\. Codex asks/)
    ).toBeInTheDocument()
  })
})
