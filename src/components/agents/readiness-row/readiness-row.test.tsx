import { cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { ReadinessSnapshot } from "@/lib/agent-contract"

const copyMock = vi.hoisted(() =>
  vi.fn<(text: string) => Promise<boolean>>(async () => true)
)
vi.mock("@/lib/utils", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/utils")>()),
  copyTextToClipboard: copyMock,
}))

import type { Installing } from "./install-progress"
import { ReadinessRow, type ReadinessRowProps } from "./readiness-row"
import {
  notInstalled,
  readinessFixture,
  readinessFor,
  ready,
} from "./test-fixtures"

function renderRow(
  snapshot: ReadinessSnapshot,
  props: Partial<ReadinessRowProps> = {}
) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      <ReadinessRow snapshot={snapshot} name="Agent" {...props} />
    </NextIntlClientProvider>
  )
}

function installing(state: Omit<Installing, "type">): ReadinessSnapshot {
  return {
    ...notInstalled("codex"),
    install: { type: "installing", ...state },
  }
}

beforeEach(() => {
  copyMock.mockClear()
})
afterEach(() => cleanup())

describe("ReadinessRow states (contract fixtures)", () => {
  it("ready: one line and a check mark, its program on hover", () => {
    renderRow(readinessFixture("ready"), { onFix: vi.fn() })
    const line = screen.getByText(
      "Signed in · 2.1.352 · Update available: 2.1.353 · Sign-in expires Dec 28, 2026"
    )
    expect(line).toHaveAttribute(
      "title",
      expect.stringContaining(
        "Your own install · /usr/local/bin/claude · 2.1.352"
      )
    )
    expect(screen.getByRole("img", { name: "Ready" })).toBeInTheDocument()
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("ready on Codeg's copy: nothing of whose it is", () => {
    renderRow(ready("codex"))
    expect(screen.getByText("Signed in · 1.0.0")).toHaveAttribute(
      "title",
      "Signed in · Ready · 1.0.0"
    )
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
      screen.getByText(/^Version 1\.4\.0 is too old \(needs 1\.5\.1 or later\)/)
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

  it("installing: says it is trying again, and can be cancelled", async () => {
    const onCancelInstall = vi.fn()
    renderRow(readinessFixture("installing"), {
      onFix: vi.fn(),
      onCancelInstall,
    })
    expect(
      screen.getByText("Connection lost. Trying again…")
    ).toBeInTheDocument()
    expect(screen.getByRole("progressbar")).toBeInTheDocument()
    await userEvent.click(
      screen.getByRole("button", { name: "Cancel install" })
    )
    expect(onCancelInstall).toHaveBeenCalledTimes(1)
  })

  it("install failed: retry, copy log, choose an installed binary", async () => {
    const onFix = vi.fn()
    renderRow(readinessFixture("install_failed"), { onFix })
    expect(screen.getByText("Install failed")).toBeInTheDocument()
    // Why, without opening the log.
    expect(screen.getByText("npm ERR! node: not found")).toBeInTheDocument()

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

  it("names the runtime that is missing", () => {
    renderRow(
      {
        instance: "gemini",
        launch: { type: "blocked", reason: "needs_runtime" },
        auth: "unknown",
        install: { type: "idle" },
        fix: "install_runtime",
        missing_runtime: "uv",
      },
      { onFix: vi.fn() }
    )
    expect(screen.getByText("Needs uv")).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: "Install uv" })
    ).toBeInTheDocument()
  })
})

describe("ReadinessRow install progress", () => {
  const MB = 1024 * 1024

  it.each([
    // Both numbers in one unit with the same digits.
    ["90 / 195 MB", 90, 195.4],
    ["0.5 / 8.0 MB", 0.5, 8],
    ["12 MB", 12, undefined],
  ])("downloading: %s", (amount, done, total) => {
    renderRow(
      installing({
        progress: 40,
        done: done * MB,
        total: total === undefined ? undefined : total * MB,
      })
    )
    expect(screen.getByText(`Downloading… ${amount}`)).toBeInTheDocument()
  })

  it("once downloaded: how far the install is", () => {
    renderRow(installing({ progress: 95, done: 8 * MB, total: 8 * MB }))
    expect(screen.getByText("Installing… 95%")).toBeInTheDocument()
  })

  it("offers no cancel once it is too late, or without a way to", () => {
    renderRow(installing({ progress: 98 }), {
      onFix: vi.fn(),
      onCancelInstall: vi.fn(),
    })
    expect(screen.queryByRole("button")).toBeNull()
    cleanup()
    renderRow(installing({ progress: 98, cancellable: true }), {
      onFix: vi.fn(),
    })
    expect(screen.queryByRole("button")).toBeNull()
  })
})

describe("ReadinessRow sign-in state", () => {
  it("shows unknown as unknown, never as signed out", () => {
    renderRow(ready("open_code", "unknown"))
    expect(
      screen.getByText("Sign-in status unknown · 1.0.0")
    ).toBeInTheDocument()
    expect(screen.queryByText(/Not signed in/)).toBeNull()
    expect(screen.queryByText(/Needs sign-in/)).toBeNull()
  })

  it("shows signed out only when the snapshot says so", () => {
    renderRow(ready("open_code", "signed_out"))
    expect(screen.getByText("Not signed in · 1.0.0")).toBeInTheDocument()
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

  it("takes another button and other ways from its list", async () => {
    const signIn = vi.fn()
    const useKey = vi.fn()
    renderRow(notInstalled("codex"), {
      onFix: vi.fn(),
      state: "No connection yet",
      action: { label: "Sign in", onClick: signIn },
      otherActions: [{ label: "Use an API key", onClick: useKey }],
    })
    expect(screen.getByText("No connection yet")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Install" })).toBeNull()
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }))
    expect(signIn).toHaveBeenCalledTimes(1)
    await userEvent.click(
      screen.getByRole("button", { name: "Use an API key" })
    )
    expect(useKey).toHaveBeenCalledTimes(1)
  })

  it("shows no actions without onFix", async () => {
    renderRow(readinessFixture("blocked"))
    await waitFor(() => expect(screen.queryByRole("button")).toBeNull())
  })
})
