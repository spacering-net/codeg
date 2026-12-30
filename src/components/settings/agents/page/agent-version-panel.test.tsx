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

import type { AgentRow, ProgramState } from "./agent-row"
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
    settled: null,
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
        fixing={null}
        fixError={null}
        doing={null}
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
/** What is wrong with a program nothing is being done to. */
const state = (program: ProgramState) => ({ program, settled: program })
/** The buttons that turn, and those that can't be pressed. */
const turning = () =>
  screen
    .getAllByRole("button")
    .filter((one) => one.getAttribute("aria-busy") === "true")
    .map((one) => one.textContent)
const disabled = () =>
  screen
    .getAllByRole<HTMLButtonElement>("button")
    .filter((one) => one.disabled)
    .map((one) => one.textContent)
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

    // One that isn't there too: it is offered for as long as it is on.
    calls.onEnable.mockClear()
    const missing = { ...state({ type: "not_installed" }), version: null }
    rerender(panel({ row: rowOf(GEMINI, missing) }))
    fireEvent.click(screen.getByRole("switch", { name: "Turn on Gemini CLI" }))
    expect(calls.onEnable).toHaveBeenCalledWith(false)

    // Its install turns it on in the end.
    const installing: ProgramState = {
      type: "installing",
      install: { type: "installing" },
    }
    rerender(panel({ row: rowOf(GEMINI, { ...missing, program: installing }) }))
    expect(screen.getByRole("switch")).toBeDisabled()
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

  it("offers no upgrade that would change nothing, and says why", () => {
    const path = "/Users/me/.gemini/bin/gemini"
    show({
      row: rowOf(
        { ...GEMINI, installed_version: "0.9.0" },
        {
          version: "0.9.0",
          readiness: {
            ...ready("gemini"),
            source: { origin: "mine", path },
            advisories: [{ type: "unused_install", version: "0.9.5", path }],
          },
        }
      ),
      latest: { version: "1.1.0" },
    })
    expect(screen.getByText("Version 0.9.0")).toBeInTheDocument()
    expect(screen.getByText("Recommended: 1.0.0")).toBeInTheDocument()
    expect(
      screen.getByText(/Version 0\.9\.5 is installed too/)
    ).toHaveTextContent(path)
    expect(buttons()).toEqual(["Re-detect", "Diagnose", "Uninstall"])
  })

  it("changes nothing but its button while it becomes another one", () => {
    const { rerender } = show({ row: rowOf(GEMINI, { newer: "1.0.1" }) })
    const before = buttons()
    const card = button("Uninstall").closest("section")!
    const words = card.textContent
    const same = () => {
      expect(card.textContent).toBe(words)
      expect(buttons()).toEqual(before)
      expect(turning()).toEqual(["Upgrade to 1.0.1"])
      expect(disabled()).toEqual(["Upgrade to 1.0.1"])
    }

    // Asked for, waiting for its turn, under way, and looked at afterwards.
    rerender(
      panel({ row: rowOf(GEMINI, { newer: "1.0.1" }), doing: "upgrade_npx" })
    )
    same()
    expect(screen.queryByRole("log")).toBeNull()
    rerender(panel({ row: rowOf(GEMINI, { newer: "1.0.1", queued: true }) }))
    same()
    expect(screen.getByRole("log")).toHaveTextContent("Waiting to upgrade")
    rerender(
      panel({
        row: rowOf(GEMINI, {
          program: {
            type: "installing",
            install: { type: "installing", upgrading: true },
          },
          newer: "1.0.1",
          busy: true,
        }),
        checks: {},
        checking: true,
        log: ["$ npm install"],
      })
    )
    same()
    expect(screen.getByRole("log")).toHaveTextContent(
      "$ npm installUpgrading to 1.0.1…"
    )
  })

  it.each([
    ["custom_install", "Custom install"],
    ["uninstall_npx", "Uninstall"],
    ["upgrade_latest", "Upgrade to unreviewed latest 1.1.0"],
  ] as const)("turns the button it was asked with (%s)", (doing, name) => {
    show({
      row: rowOf(GEMINI, {
        program:
          doing === "uninstall_npx"
            ? { type: "removing" }
            : { type: "installing", install: { type: "installing" } },
      }),
      latest: { version: "1.1.0" },
      doing,
    })
    expect(turning()).toEqual([name])
    expect(disabled()).toEqual([name])
  })

  it("keeps the log once it is over", () => {
    show({ log: ["$ npm install", "Installed"] })
    expect(screen.getByRole("log")).toHaveTextContent("Installed")
    expect(turning()).toEqual([])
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
          ...state({ type: "not_installed" }),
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
        { ...state({ type: "not_installed" }), version: null }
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
    const needs = "Version 1.4.0 is too old (needs 1.5.1 or later)"
    const { rerender } = show({
      row: rowOf(PI, {
        ...state({ type: "too_old" }),
        readiness,
        version: "1.4.0",
      }),
    })
    expect(screen.getByText("Version 1.4.0")).toBeInTheDocument()
    expect(screen.getByText(needs)).toBeInTheDocument()
    expect(
      screen.getAllByRole("button", { name: "Use Codeg's copy" })
    ).toHaveLength(1)
    press("Use Codeg's copy")
    expect(calls.onFix).toHaveBeenCalledWith("use_managed")
    expect(button("Copy command")).toBeInTheDocument()

    // And goes on saying so while that is under way.
    const install = { type: "installing", progress: 40 } as const
    rerender(
      panel({
        row: rowOf(PI, {
          program: { type: "installing", install },
          settled: { type: "too_old" },
          readiness: { ...readiness, install },
          version: "1.4.0",
        }),
      })
    )
    expect(screen.getByText(needs)).toBeInTheDocument()
  })

  it("of Codeg's own that doesn't work is installed again", () => {
    show({
      row: rowOf(PI, {
        ...state({ type: "broken", why: "broken" }),
        readiness: {
          ...ready("pi"),
          launch: { type: "blocked", reason: "broken" },
          fix: "install",
        },
      }),
    })
    press(enMessages.AgentReadiness.fix.install)
    expect(calls.onFix).toHaveBeenCalledWith("install")
  })

  it("that couldn't be installed says why", () => {
    show({
      row: rowOf(PI, {
        ...state({ type: "broken", why: "install_failed" }),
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

  it("says in the log how far an install is, and stops it there", () => {
    const installing = {
      type: "installing",
      install: { type: "installing", progress: 40, cancellable: true },
    } as const
    const { rerender } = show({
      row: rowOf(
        { ...PI, installed_version: null },
        {
          program: installing,
          settled: { type: "not_installed" },
          readiness: notInstalled("pi"),
          version: null,
        }
      ),
    })
    expect(screen.getByText("Not installed")).toBeInTheDocument()
    expect(turning()).toEqual(["Install"])
    expect(screen.getByRole("log")).toHaveTextContent("Installing… 40%")
    press("Cancel install")
    expect(calls.onAct).toHaveBeenCalledWith("cancel_install")

    // Beside a copy of the user's it is Codeg's that is installed.
    rerender(
      panel({ row: rowOf(PI, { program: installing, readiness: MINE }) })
    )
    expect(turning()).toEqual(["Use Codeg's copy"])
  })

  it("turns the fix that is running", () => {
    show({
      row: rowOf(PI, {
        readiness: { ...MINE, source_chosen: true },
        busy: true,
      }),
      checks: {},
      fixing: "use_automatic",
    })
    expect(turning()).toHaveLength(1)
    expect(disabled()).toEqual(turning())
    expect(button("Use Codeg's copy")).toBeEnabled()
  })

  it("can be a newer release than the recommended one", () => {
    show({ latest: { version: "1.1.0" } })
    press("Upgrade to unreviewed latest 1.1.0")
    expect(calls.onCheckFix).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "upgrade_latest", payload: "1.1.0" })
    )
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
    const { rerender } = show({ checking: true })
    expect(turning()).toEqual(["Re-detect"])
    // Later ones where they were asked for.
    const checks = { error: "no answer" }
    rerender(panel({ checks }))
    expect(screen.getByRole("alert")).toHaveTextContent("no answer")
    rerender(panel({ checks, checking: true }))
    expect(turning()).toEqual([])
    press("Re-detect")
    expect(calls.onRecheck).toHaveBeenCalled()
    expect(turning()).toEqual(["Re-detect"])
    rerender(panel({ checks }))
    expect(turning()).toEqual([])
  })
})
