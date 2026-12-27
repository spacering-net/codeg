import { cleanup, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  agentReadiness,
  readinessRowId,
} from "@/components/agents/readiness-row"
import {
  needsSignIn,
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import {
  claude,
  source,
} from "@/components/settings/agents/sources/test-fixtures"
import type { KindSources, ReadinessSnapshot } from "@/lib/agent-contract"

const h = vi.hoisted(() => ({
  kinds: null as KindSources[] | null,
  openSettingsWindow: vi.fn(async () => {}),
  openUrl: vi.fn(async () => {}),
}))

vi.mock("@/lib/api", () => ({ openSettingsWindow: h.openSettingsWindow }))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  openUrl: h.openUrl,
}))
vi.mock("@/stores/sources-store", () => ({
  useSources: (kind: string) => ({
    kinds: h.kinds,
    current: h.kinds?.find((one) => one.kind === kind) ?? null,
  }),
}))

import { AgentSetupRow } from "./agent-setup-row"
import type { AgentSetup } from "./use-agent-setup"

const setup = {
  fix: vi.fn(),
  installGuide: vi.fn((): string | null => null),
  cancelInstall: vi.fn(),
  connect: vi.fn(),
  changeKey: vi.fn(),
  recheck: vi.fn(),
}

function renderRow(snapshots: ReadinessSnapshot[], kinds: KindSources[]) {
  h.kinds = kinds
  render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <AgentSetupRow
        setup={
          {
            ...setup,
            snapshots,
            busy: new Set(),
            errors: {},
          } as unknown as AgentSetup
        }
        snapshot={agentReadiness(snapshots, kinds)[0]}
      />
    </NextIntlClientProvider>
  )
  return document.getElementById(readinessRowId("claude_code"))!
}

beforeEach(() => vi.clearAllMocks())
afterEach(cleanup)

describe("AgentSetupRow", () => {
  it("shows the account the terminal is signed in to, and nothing to do", () => {
    const row = renderRow(
      [ready("claude_code")],
      [claude([source("claude_code", { account: "you@example.com" })])]
    )
    expect(row).toHaveTextContent("you@example.com · 1.0.0")
    expect(screen.getByRole("img", { name: "Ready" })).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("says when the address comes from an environment variable", () => {
    const row = renderRow(
      [ready("claude_code", "unknown")],
      [
        claude([
          source("claude_code", {
            source_type: "own",
            by_key: true,
            host: "open.bigmodel.cn",
            found_in: { type: "variable", name: "ANTHROPIC_BASE_URL" },
          }),
        ]),
      ]
    )
    expect(row).toHaveTextContent(
      "open.bigmodel.cn · from the environment variable ANTHROPIC_BASE_URL"
    )
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("offers signing in and a key while there is nothing to run on", async () => {
    const row = renderRow([needsSignIn("claude_code")], [claude([])])
    expect(row).toHaveTextContent("No connection yet")
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }))
    expect(setup.connect).toHaveBeenLastCalledWith("claude_code", "login")
    await userEvent.click(
      screen.getByRole("button", { name: "Use an API key" })
    )
    expect(setup.connect).toHaveBeenLastCalledWith("claude_code", "key")
    expect(setup.fix).not.toHaveBeenCalled()
  })

  it("offers a key alone as the one thing to do", async () => {
    renderRow(
      [needsSignIn("claude_code")],
      [claude([], { add: { key: { env: "ANTHROPIC_API_KEY" } } })]
    )
    expect(screen.getAllByRole("button")).toHaveLength(1)
    await userEvent.click(
      screen.getByRole("button", { name: "Use an API key" })
    )
    expect(setup.connect).toHaveBeenLastCalledWith("claude_code", "key")
  })

  it("leads to the settings of an agent that is connected its own way", async () => {
    renderRow([needsSignIn("claude_code")], [claude([], { add: {} })])
    await userEvent.click(screen.getByRole("button", { name: "Open settings" }))
    expect(h.openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "claude_code",
    })
  })

  it("leads to the settings while every connection is off", async () => {
    const off = claude([source("claude_code", { enabled: false })], {
      next: { type: "no_source", why: { type: "all_off" } },
    })
    const row = renderRow([ready("claude_code")], [off])
    expect(row).toHaveTextContent("All connections off")
    await userEvent.click(screen.getByRole("button", { name: "Open settings" }))
    expect(h.openSettingsWindow).toHaveBeenCalledWith("agents", {
      agentType: "claude_code",
    })
  })

  it("never says signed out when it can't tell", async () => {
    const row = renderRow(
      [ready("claude_code", "unknown")],
      [claude([source("claude_code", { source_type: "own" })])]
    )
    expect(row).toHaveTextContent(
      "Same as terminal · couldn't confirm the sign-in"
    )
    // It can be used all the same.
    expect(screen.getByRole("img", { name: "Ready" })).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Check again" }))
    expect(setup.recheck).toHaveBeenCalledWith("claude_code")
  })

  it("signs in to the login that needs it", async () => {
    const row = renderRow(
      [ready("claude_code"), needsSignIn("claude_code@work")],
      [
        claude([source("claude_code@work", { name: "Work" })], {
          next: { type: "no_source", why: { type: "sign_in_needed" } },
        }),
      ]
    )
    expect(row).toHaveTextContent("Work")
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }))
    expect(setup.fix).toHaveBeenCalledWith("claude_code@work", "sign_in")
  })

  it("asks for another key where the only one isn't accepted", async () => {
    const row = renderRow(
      [needsSignIn("claude_code"), needsSignIn("claude_code@glm")],
      [
        claude(
          [
            source("claude_code@glm", {
              source_type: "provider",
              name: "GLM",
              key_hint: "1f2a",
            }),
          ],
          { next: { type: "no_source", why: { type: "sign_in_needed" } } }
        ),
      ]
    )
    expect(row).toHaveTextContent("Key not accepted · GLM")
    expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull()
    await userEvent.click(
      screen.getByRole("button", { name: "Change the key" })
    )
    expect(setup.changeKey).toHaveBeenCalledWith("claude_code@glm")
  })

  it("leads to the settings for a key the agent's own files hold", async () => {
    renderRow(
      [needsSignIn("claude_code")],
      [
        claude([source("claude_code", { source_type: "own", by_key: true })], {
          next: { type: "no_source", why: { type: "sign_in_needed" } },
        }),
      ]
    )
    expect(screen.getAllByRole("button")).toHaveLength(1)
    expect(
      screen.getByRole("button", { name: "Open settings" })
    ).toBeInTheDocument()
  })

  it("shows how to install one that Codeg can't install", async () => {
    setup.installGuide.mockReturnValueOnce("https://kiro.example/install")
    const row = renderRow([notInstalled("claude_code")], [claude([])])
    expect(row).toHaveTextContent("Not installed")
    expect(screen.queryByRole("button", { name: "Install" })).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "Install guide" }))
    expect(h.openUrl).toHaveBeenCalledWith("https://kiro.example/install")
    expect(setup.fix).not.toHaveBeenCalled()
  })

  it("installs what isn't there before anything about its connections", async () => {
    const row = renderRow([notInstalled("claude_code")], [claude([])])
    expect(row).toHaveTextContent("Not installed")
    await userEvent.click(screen.getByRole("button", { name: "Install" }))
    expect(setup.fix).toHaveBeenCalledWith("claude_code", "install")
  })
})
