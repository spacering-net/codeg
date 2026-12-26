import { fireEvent, render, screen } from "@testing-library/react"
import { createTranslator, NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { ready } from "@/components/agents/readiness-row/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"
import type { AcpAgentInfo } from "@/lib/types"

import type { AgentRow } from "./agent-row"
import {
  AgentStatusPanel,
  copyChoices,
  type AgentStatusPanelProps,
} from "./agent-status-panel"
import { setAcpTranslator, type AcpTranslator } from "./common"
import { agentInfo } from "./test-fixtures"

const MINE: ReadinessSnapshot = {
  ...ready("pi"),
  source: { origin: "mine", path: "/opt/pi/bin/pi" },
}

function rowOf(
  agent: Partial<AcpAgentInfo>,
  readiness: ReadinessSnapshot | null = null
): AgentRow {
  return {
    agent: agentInfo(agent),
    enabled: true,
    state: { type: "ready" },
    readiness,
    connection: null,
    running: 0,
    version: "1.0.0",
    newer: null,
    action: null,
    busy: false,
  }
}

const PI = { agent_type: "pi", distribution_type: "native" } as const
const GEMINI = rowOf({ agent_type: "gemini", name: "Gemini CLI" })

const calls = {
  onFix: vi.fn(),
  onCancelInstall: vi.fn(),
  onCheckFix: vi.fn(),
  onDiagnose: vi.fn(),
}

function panel(props: Partial<AgentStatusPanelProps>) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AgentStatusPanel
        row={GEMINI}
        checks={undefined}
        checking={false}
        latest={null}
        fixing={false}
        fixError={null}
        changing={null}
        log={[]}
        {...calls}
        {...props}
      />
    </NextIntlClientProvider>
  )
}

const show = (props: Partial<AgentStatusPanelProps> = {}) =>
  render(panel(props))

const versionCard = () =>
  screen.getByRole("button", { name: /^Version Status/ })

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
  it("offers Codeg's copy in place of the user's own", () => {
    expect(copyChoices(rowOf(PI, MINE))).toEqual([
      "choose_binary",
      "use_managed",
    ])
    expect(copyChoices(rowOf(PI, ready("pi")))).toEqual(["choose_binary"])
  })

  it("has a way back once a copy was chosen", () => {
    expect(
      copyChoices(rowOf(PI, { ...ready("pi"), source_chosen: true }))
    ).toEqual(["choose_binary", "use_automatic"])
  })

  it("doesn't repeat what readiness offers, and asks only where there is a choice", () => {
    expect(copyChoices(rowOf(PI, { ...MINE, fix: "use_managed" }))).toEqual([
      "choose_binary",
    ])
    expect(copyChoices(rowOf(PI))).toEqual([])
    expect(copyChoices(rowOf({ agent_type: "gemini" }, MINE))).toEqual([])
  })
})

describe("AgentStatusPanel", () => {
  it("leaves the user's own copy to them, and offers another one", () => {
    show({ row: rowOf(PI, MINE) })
    fireEvent.click(versionCard())
    expect(
      screen.getByText(/Your own install at \/opt\/pi\/bin\/pi/)
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Uninstall" })).toBeNull()

    fireEvent.click(screen.getByRole("button", { name: "Use Codeg's copy" }))
    expect(calls.onFix).toHaveBeenCalledWith("use_managed")
    fireEvent.click(screen.getByRole("button", { name: "Diagnose" }))
    expect(calls.onDiagnose).toHaveBeenCalled()
  })

  it("folds a check that passed, and leaves one that didn't open", () => {
    const { rerender } = show()
    expect(versionCard()).toHaveAttribute("aria-expanded", "false")
    expect(screen.queryByRole("button", { name: "Uninstall" })).toBeNull()
    fireEvent.click(versionCard())
    fireEvent.click(screen.getByRole("button", { name: "Uninstall" }))
    expect(calls.onCheckFix).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "uninstall_npx" })
    )

    rerender(panel({ row: rowOf({ installed_version: null }) }))
    expect(screen.getByRole("button", { name: "Install" })).toBeEnabled()
  })

  it("opens for a newer release, at the start of a line it shares with Custom install", () => {
    const { rerender } = show()
    rerender(panel({ latest: { version: "1.1.0" } }))
    const offer = screen.getByRole("button", {
      name: "Upgrade to unreviewed latest 1.1.0",
    })
    expect(offer.nextElementSibling).toBe(
      screen.getByRole("button", { name: "Custom install" })
    )
    expect(offer.parentElement?.children).toHaveLength(2)
    expect(offer).toHaveClass("me-auto")
    fireEvent.click(offer)
    expect(calls.onCheckFix).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "upgrade_latest", payload: "1.1.0" })
    )
  })

  it("leaves a card the user folded by hand", () => {
    const { rerender } = show()
    fireEvent.click(versionCard())
    fireEvent.click(versionCard())
    rerender(panel({ latest: { version: "1.1.0" } }))
    const offer = { name: "Upgrade to unreviewed latest 1.1.0" }
    expect(screen.queryByRole("button", offer)).toBeNull()
    fireEvent.click(versionCard())
    expect(screen.getByRole("button", offer)).toBeInTheDocument()
  })

  it("changes one package at a time, whichever agent's", () => {
    show({
      latest: { version: "1.1.0" },
      changing: { agentType: "codex", kind: "install_npx" },
    })
    for (const name of [
      "Uninstall",
      "Custom install",
      "Upgrade to unreviewed latest 1.1.0",
    ]) {
      expect(screen.getByRole("button", { name })).toBeDisabled()
    }
    expect(screen.getByRole("button", { name: "Diagnose" })).toBeEnabled()
  })

  it("shows what the checks found, why they failed, and what an install printed", () => {
    show({
      checking: true,
      checks: {
        result: {
          agent_type: "gemini",
          agent_name: "Gemini CLI",
          passed: false,
          adapter: null,
          checks: [
            {
              check_id: "node_available",
              label: "Node.js",
              status: "fail",
              message: "Node.js 18 is too old",
              fixes: [
                {
                  label: "Get Node.js",
                  kind: "open_url",
                  payload: "https://nodejs.org",
                },
              ],
            },
          ],
        },
        error: "no answer",
      },
      log: ["fetching", "ERROR: no space left"],
    })
    expect(screen.getByText("Node.js 18 is too old")).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: "Get Node.js" }))
    expect(calls.onCheckFix).toHaveBeenCalledWith(
      expect.objectContaining({ kind: "open_url" })
    )
    expect(screen.getByRole("alert")).toHaveTextContent("no answer")
    expect(screen.getByRole("status")).toHaveTextContent("Checking…")
    expect(screen.getByRole("log")).toHaveTextContent("no space left")
  })
})
