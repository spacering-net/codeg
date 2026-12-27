import { fireEvent, render, screen } from "@testing-library/react"
import { createTranslator, NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  notInstalled,
  readinessFor,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import type { AcpAgentInfo } from "@/lib/types"

import type { AgentRow } from "./agent-row"
import {
  AgentVersionPanel,
  copyChoices,
  type AgentVersionPanelProps,
} from "./agent-version-panel"
import { setAcpTranslator, type AcpTranslator } from "./common"
import { agentInfo } from "./test-fixtures"

const MINE: ReadinessSnapshot = {
  ...ready("pi"),
  source: { origin: "mine", path: "/opt/pi/bin/pi" },
}

function rowOf(
  agent: Partial<AcpAgentInfo>,
  more: Partial<AgentRow> = {}
): AgentRow {
  return {
    agent: agentInfo(agent),
    enabled: true,
    program: null,
    problem: null,
    readiness: null,
    connection: null,
    version: "1.0.0",
    newer: null,
    busy: false,
    queued: false,
    ...more,
  }
}

const PI = { agent_type: "pi", distribution_type: "native" } as const
const GEMINI = { agent_type: "gemini", name: "Gemini CLI" } as const

const calls = {
  onEnable: vi.fn(),
  onAct: vi.fn(),
  onFix: vi.fn(),
  onCheckFix: vi.fn(),
  onRecheck: vi.fn(),
  onDiagnose: vi.fn(),
}

function panel(props: Partial<AgentVersionPanelProps>) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <AgentVersionPanel
        row={rowOf(GEMINI)}
        checks={undefined}
        checking={false}
        latest={null}
        fixing={false}
        fixError={null}
        changing={null}
        blocked={false}
        log={[]}
        {...calls}
        {...props}
      />
    </NextIntlClientProvider>
  )
}

const show = (props: Partial<AgentVersionPanelProps> = {}) =>
  render(panel(props))
const button = (name: string) => screen.getByRole("button", { name })
const press = (name: string) => fireEvent.click(button(name))
const buttons = () =>
  screen.getAllByRole("button").map((one) => one.textContent)

beforeEach(() => {
  vi.clearAllMocks()
  setAcpTranslator(
    createTranslator({
      locale: "en",
      messages: enMessages,
      namespace: "AcpAgentSettings",
    }) as unknown as AcpTranslator
  )
})

describe("copyChoices", () => {
  const choices = (readiness: ReadinessSnapshot | null) =>
    copyChoices(rowOf(PI, { readiness }))

  it("offers Codeg's copy in place of the user's own", () => {
    expect(choices(MINE)).toEqual(["choose_binary", "use_managed"])
    expect(choices(ready("pi"))).toEqual(["choose_binary"])
  })

  it("has a way back once a copy was chosen", () => {
    expect(choices({ ...ready("pi"), source_chosen: true })).toEqual([
      "choose_binary",
      "use_automatic",
    ])
  })

  it("asks only where there is a choice", () => {
    expect(choices(null)).toEqual([])
    expect(copyChoices(rowOf(GEMINI, { readiness: MINE }))).toEqual([])
  })
})

describe("the version of an agent", () => {
  it("is there once, with what can be done about it", () => {
    show()
    expect(screen.getAllByText(/1\.0\.0/)).toHaveLength(1)
    expect(screen.getByText("Version 1.0.0")).toBeInTheDocument()
    expect(screen.getByText("Already latest.")).toBeInTheDocument()
    // Away from the others, and in the colour of what it does.
    expect(buttons()).toEqual([
      "Re-detect",
      "Diagnose",
      "Custom install",
      "Uninstall",
    ])
    expect(button("Uninstall")).toHaveAttribute("data-variant", "destructive")
    press("Uninstall")
    expect(calls.onCheckFix).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "uninstall_npx" })
    )
    press("Re-detect")
    expect(calls.onRecheck).toHaveBeenCalled()
  })

  it("turns the agent on and off", () => {
    const { rerender } = show()
    fireEvent.click(screen.getByRole("switch", { name: "Turn on Gemini CLI" }))
    expect(calls.onEnable).toHaveBeenCalledWith(false)

    // One that isn't there is installed first.
    rerender(
      panel({ row: rowOf(GEMINI, { program: { type: "not_installed" } }) })
    )
    expect(screen.queryByRole("switch")).toBeNull()
  })

  it("is raised with one button", () => {
    show({
      row: rowOf(
        { ...GEMINI, installed_version: "0.9.0" },
        { version: "0.9.0", newer: "1.0.0" }
      ),
    })
    // Which one is recommended, and that it is newer, is on the button.
    expect(screen.queryByText(/Recommended|Upgrade available/)).toBeNull()
    expect(screen.queryByRole("button", { name: "Upgrade" })).toBeNull()
    expect(button("Upgrade to 1.0.0")).toHaveAttribute(
      "data-variant",
      "default"
    )
    press("Upgrade to 1.0.0")
    expect(calls.onAct).toHaveBeenCalledWith("update")
  })

  it("stays while it becomes another one", () => {
    show({
      row: rowOf(GEMINI, {
        program: {
          type: "installing",
          install: { type: "installing", upgrading: true },
        },
        newer: "1.0.1",
      }),
      blocked: true,
    })
    expect(screen.getByText("Version 1.0.0")).toBeInTheDocument()
    expect(screen.getByText("Upgrading to 1.0.1…")).toBeInTheDocument()
    expect(buttons()).toEqual([
      "Re-detect",
      "Diagnose",
      "Custom install",
      "Uninstall",
    ])
    expect(button("Uninstall")).toBeDisabled()
    expect(button("Custom install")).toBeDisabled()
  })

  it("waits for its turn", () => {
    show({
      row: rowOf(GEMINI, { newer: "1.0.1", queued: true }),
      blocked: true,
    })
    expect(screen.getByText("Version 1.0.0")).toBeInTheDocument()
    expect(screen.getByText("Waiting to upgrade")).toBeInTheDocument()
    expect(button("Upgrade to 1.0.1")).toBeDisabled()
    expect(button("Uninstall")).toBeDisabled()
  })

  it("says why it isn't the newer one", () => {
    const readiness = {
      ...ready("gemini"),
      install: { type: "failed", log: "fetching\nno space left" },
    } as const
    const { rerender } = show({
      row: rowOf(GEMINI, { newer: "1.0.1", readiness }),
    })
    expect(screen.getByText("Version 1.0.0")).toBeInTheDocument()
    expect(screen.getByText("no space left")).toBeInTheDocument()
    expect(button("Copy log")).toBeInTheDocument()
    expect(button("Upgrade to 1.0.1")).toBeEnabled()

    // It was brought there some other way.
    rerender(panel({ row: rowOf(GEMINI, { readiness }) }))
    expect(screen.queryByText("no space left")).toBeNull()
  })

  it("says whose copy it is only of the user's own", () => {
    show({ row: rowOf(PI, { readiness: ready("pi") }) })
    expect(screen.queryByText(/Codeg/)).toBeNull()
  })

  it("leaves the user's own copy to them, and offers another one", () => {
    show({ row: rowOf(PI, { readiness: MINE }) })
    expect(
      screen.getByText("Your own install · /opt/pi/bin/pi")
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Uninstall" })).toBeNull()
    press("Use Codeg's copy")
    expect(calls.onFix).toHaveBeenCalledWith("use_managed")
    press("Diagnose")
    expect(calls.onDiagnose).toHaveBeenCalled()
  })

  it("is installed with one button, and says which one that will be", () => {
    show({
      row: rowOf(
        { ...GEMINI, installed_version: null },
        {
          program: { type: "not_installed" },
          readiness: notInstalled("gemini"),
          version: null,
        }
      ),
    })
    expect(screen.getByText("Not installed")).toBeInTheDocument()
    expect(screen.getByText(/^Recommended: 1\.0\.0/)).toBeInTheDocument()
    expect(buttons()).toEqual([
      "Re-detect",
      "Diagnose",
      "Install",
      "Custom install",
    ])
    press("Install")
    expect(calls.onAct).toHaveBeenCalledWith("install")
  })

  it("isn't installed where there is none for this computer", () => {
    show({
      row: rowOf(
        { ...GEMINI, installed_version: null, available: false },
        { program: { type: "not_installed" }, version: null }
      ),
    })
    expect(
      screen.getByText(/Current platform does not support this agent/)
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Install" })).toBeNull()
  })

  it("that is too old says what it needs, and what helps", () => {
    const readiness = readinessFor("pi", "blocked", {
      update_command: "pi update",
    })
    show({
      row: rowOf(PI, {
        program: { type: "too_old" },
        readiness,
        version: "1.4.0",
      }),
    })
    expect(screen.getByText("Version 1.4.0")).toBeInTheDocument()
    expect(
      screen.getByText("Version 1.4.0 is too old (needs 1.5.1 or later)")
    ).toBeInTheDocument()
    expect(
      screen.getAllByRole("button", { name: "Use Codeg's copy" })
    ).toHaveLength(1)
    press("Use Codeg's copy")
    expect(calls.onFix).toHaveBeenCalledWith("use_managed")
    expect(button("Copy command")).toBeInTheDocument()
  })

  it("that couldn't be installed says why", () => {
    show({
      row: rowOf(PI, {
        program: { type: "broken", why: "install_failed" },
        readiness: {
          ...notInstalled("pi"),
          install: { type: "failed", log: "fetching\nno space left" },
        },
        version: null,
      }),
    })
    expect(screen.getByText("Install failed")).toBeInTheDocument()
    expect(screen.getByText("no space left")).toBeInTheDocument()
    expect(button("Copy log")).toBeInTheDocument()
    press("Retry")
    expect(calls.onAct).toHaveBeenCalledWith("retry")
  })

  it("while it is installed is how far that is", () => {
    show({
      row: rowOf(PI, {
        program: {
          type: "installing",
          install: { type: "installing", progress: 40, cancellable: true },
        },
      }),
      changing: { agentType: "pi", kind: "install_npx" },
      blocked: true,
      log: ["fetching"],
    })
    expect(screen.getByText("Installing… 40%")).toBeInTheDocument()
    expect(screen.getByRole("progressbar")).toBeInTheDocument()
    press("Cancel install")
    expect(calls.onAct).toHaveBeenCalledWith("cancel_install")
    expect(screen.getByRole("log")).toHaveTextContent("fetching")
  })

  it("can be a newer release than the recommended one", () => {
    show({ latest: { version: "1.1.0" } })
    press("Upgrade to unreviewed latest 1.1.0")
    expect(calls.onCheckFix).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "upgrade_latest", payload: "1.1.0" })
    )
  })

  it("is changed one agent at a time", () => {
    show({
      row: rowOf(GEMINI, { newer: "1.0.1" }),
      latest: { version: "1.1.0" },
      changing: { agentType: "codex", kind: "install_npx" },
      blocked: true,
    })
    // An upgrade waits for the others by itself.
    expect(button("Upgrade to 1.0.1")).toBeEnabled()
    for (const name of [
      "Uninstall",
      "Custom install",
      "Upgrade to unreviewed latest 1.1.0",
    ]) {
      expect(button(name)).toBeDisabled()
    }
    expect(button("Diagnose")).toBeEnabled()
  })
})

describe("what an agent needs", () => {
  const check = (check_id: string, status: "pass" | "fail") => ({
    check_id,
    label: check_id,
    status,
    message: `${check_id}: ${status}`,
    fixes: [
      {
        label: `Get ${check_id}`,
        kind: "open_url" as const,
        payload: "https://nodejs.org",
      },
    ],
  })

  it("is listed where it is missing, not where it is there", () => {
    show({
      checks: {
        result: {
          agent_type: "gemini",
          agent_name: "Gemini CLI",
          passed: false,
          adapter: null,
          checks: [
            check("node_available", "fail"),
            check("npm_available", "pass"),
            // The program's own row says so.
            check("native_cli", "fail"),
          ],
        },
      },
    })
    expect(screen.getByText("node_available: fail")).toBeInTheDocument()
    expect(screen.queryByText(/npm_available|native_cli/)).toBeNull()
    press("Get node_available")
    expect(calls.onCheckFix).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "open_url" })
    )
  })

  it("says that it is looked at, and why that failed", () => {
    show({ checking: true, checks: { error: "no answer" } })
    expect(button("Re-detect")).toBeDisabled()
    expect(screen.getByRole("alert")).toHaveTextContent("no answer")
  })
})
