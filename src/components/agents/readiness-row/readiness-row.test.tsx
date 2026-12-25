import { cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { ReadinessFix, ReadinessSnapshot } from "@/lib/agent-contract"

const copyMock = vi.hoisted(() =>
  vi.fn<(text: string) => Promise<boolean>>(async () => true)
)
vi.mock("@/lib/utils", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/utils")>()),
  copyTextToClipboard: copyMock,
}))

import { ReadinessRow } from "./readiness-row"
import { readinessFixture, readinessFor, ready } from "./test-fixtures"

function renderRow(
  snapshot: ReadinessSnapshot,
  props: {
    onFix?: (fix: ReadinessFix) => void
    busy?: boolean
    error?: string
  } = {}
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <ReadinessRow snapshot={snapshot} name="Agent" {...props} />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  copyMock.mockClear()
})
afterEach(() => cleanup())

describe("ReadinessRow states (contract fixtures)", () => {
  it("ready: the source badge, version and sign-in state", () => {
    renderRow(readinessFixture("ready"), { onFix: vi.fn() })
    expect(
      screen.getByText("Mine · /usr/local/bin/claude · 2.1.352")
    ).toBeInTheDocument()
    expect(screen.getByText("Signed in")).toBeInTheDocument()
    expect(screen.getByText("Update available: 2.1.353")).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("ready on Codeg's copy: no path", () => {
    renderRow(ready("codex"))
    expect(screen.getByText("Codeg's · 1.0.0")).toBeInTheDocument()
  })

  it("checking: a spinner and no action", () => {
    renderRow(readinessFixture("checking"), { onFix: vi.fn() })
    expect(screen.getByText("Checking…")).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("too old: the versions and the one fix", async () => {
    const onFix = vi.fn()
    renderRow(readinessFixture("blocked"), { onFix })
    expect(
      screen.getByText("Version 1.4.0 is too old (needs 1.5.1 or later)")
    ).toBeInTheDocument()
    await userEvent.click(
      screen.getByRole("button", { name: "Use Codeg's copy" })
    )
    expect(onFix).toHaveBeenCalledWith("use_managed")
  })

  it("too old with update mine: copies the update command", async () => {
    renderRow(
      readinessFor("claude_code", "blocked", {
        fix: "update_mine",
        update_command: "claude update",
      }),
      { onFix: vi.fn() }
    )
    expect(
      screen.getByRole("button", { name: "Update mine" })
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Copy command" }))
    expect(copyMock).toHaveBeenCalledWith("claude update")
    expect(
      await screen.findByRole("button", { name: "Copied" })
    ).toBeInTheDocument()
  })

  it("installing: progress on the row, no action", () => {
    renderRow(readinessFixture("installing"), { onFix: vi.fn() })
    expect(screen.getAllByText("Installing… 42%").length).toBeGreaterThan(0)
    expect(screen.getByRole("progressbar")).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("install failed: retry, copy log, choose an installed binary", async () => {
    const onFix = vi.fn()
    renderRow(readinessFixture("install_failed"), { onFix })
    expect(screen.getByText("Install failed")).toBeInTheDocument()

    await userEvent.click(screen.getByRole("button", { name: "Retry" }))
    expect(onFix).toHaveBeenLastCalledWith("install_runtime")

    await userEvent.click(
      screen.getByRole("button", { name: "Choose an installed binary…" })
    )
    expect(onFix).toHaveBeenLastCalledWith("choose_binary")

    await userEvent.click(screen.getByRole("button", { name: "Copy log" }))
    expect(copyMock).toHaveBeenCalledWith("npm ERR! node: not found")
  })

  it("an unknown reason and fix: a generic state and no action", () => {
    renderRow(readinessFixture("unknown_reason"), { onFix: vi.fn() })
    expect(screen.getByText("Can't start")).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it.each([
    ["not_installed", "install", "Not installed", "Install"],
    ["needs_runtime", "install_runtime", "Needs Node.js", "Install Node.js"],
    ["disabled", "enable", "Turned off", "Turn on"],
    ["needs_sign_in", "sign_in", "Needs sign-in", "Sign in"],
  ] as const)(
    "%s: its state and its fix",
    async (reason, fix, stateText, buttonText) => {
      const onFix = vi.fn()
      renderRow(
        {
          instance: "codex",
          launch: { type: "blocked", reason },
          auth: reason === "needs_sign_in" ? "signed_out" : "unknown",
          install: { type: "idle" },
          fix,
        },
        { onFix }
      )
      expect(screen.getByText(stateText)).toBeInTheDocument()
      await userEvent.click(screen.getByRole("button", { name: buttonText }))
      expect(onFix).toHaveBeenCalledWith(fix)
    }
  )
})

describe("ReadinessRow sign-in state", () => {
  it("shows unknown as unknown, never as signed out", () => {
    renderRow(ready("open_code", "unknown"))
    expect(screen.getByText("Sign-in status unknown")).toBeInTheDocument()
    expect(screen.queryByText("Not signed in")).toBeNull()
    expect(screen.queryByText("Needs sign-in")).toBeNull()
  })

  it("shows signed out only when the snapshot says so", () => {
    renderRow(ready("open_code", "signed_out"))
    expect(screen.getByText("Not signed in")).toBeInTheDocument()
  })
})

describe("ReadinessRow behaviour", () => {
  it("announces its state politely", () => {
    renderRow(readinessFixture("checking"))
    const live = screen.getByText("Checking…").closest("[aria-live]")
    expect(live).toHaveAttribute("aria-live", "polite")
  })

  it("disables its action while the fix runs", () => {
    renderRow(readinessFixture("blocked"), { onFix: vi.fn(), busy: true })
    expect(
      screen.getByRole("button", { name: "Use Codeg's copy" })
    ).toBeDisabled()
  })

  it("shows the last fix's error", () => {
    renderRow(readinessFixture("blocked"), {
      onFix: vi.fn(),
      error: "download failed",
    })
    expect(screen.getByRole("alert")).toHaveTextContent("download failed")
  })

  it("shows no actions without onFix", async () => {
    renderRow(readinessFixture("blocked"))
    await waitFor(() => expect(screen.queryByRole("button")).toBeNull())
  })
})
