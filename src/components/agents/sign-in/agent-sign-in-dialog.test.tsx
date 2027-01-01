import { StrictMode, useState } from "react"
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { AgentSignInDialog } from "@/components/agents/sign-in"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import type {
  ReadinessSnapshot,
  SignInFlow,
  SignInInteraction,
} from "@/lib/agent-contract"
import {
  cancelAgentSignIn,
  confirmAgentSignIn,
  getAgentSignIn,
  startAgentSignIn,
  submitAgentSignInCode,
  subscribeAgentSignIn,
} from "@/lib/api/agent-auth"
import {
  applyReadinessFix,
  listAgentReadiness,
  refreshAgentReadiness,
} from "@/lib/api/agent-readiness"
import { listSources } from "@/lib/api/sources"
import { copyTextToClipboard } from "@/lib/utils"
import { resetSourcesForTest, useSourcesStore } from "@/stores/sources-store"

import { isSignInWatched } from "./sign-in-watch"

// next-intl: echo the key (and its values) so tests assert on keys.
vi.mock("next-intl", () => ({
  useTranslations:
    () =>
    (key: string, values?: Record<string, unknown>): string =>
      values ? `${key} ${JSON.stringify(values)}` : key,
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock("@/lib/api/agent-auth", () => ({
  startAgentSignIn: vi.fn(),
  submitAgentSignInCode: vi.fn(),
  confirmAgentSignIn: vi.fn(),
  cancelAgentSignIn: vi.fn(),
  getAgentSignIn: vi.fn(),
  subscribeAgentSignIn: vi.fn(),
}))

const platform = vi.hoisted(() => ({
  isDesktop: vi.fn(() => false),
  openUrl: vi.fn<(url: string) => Promise<void>>(async () => {}),
  onTransportReconnect: vi.fn<(callback: () => void) => () => void>(
    () => () => {}
  ),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  ...platform,
}))

vi.mock("@/lib/api/agent-readiness", () => ({
  refreshAgentReadiness: vi.fn(),
  listAgentReadiness: vi.fn(),
  applyReadinessFix: vi.fn(),
}))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))

// Keep cn() real; only stub the clipboard write.
vi.mock("@/lib/utils", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/utils")>()),
  copyTextToClipboard: vi.fn().mockResolvedValue(true),
}))

// The real view needs xterm; what matters is which PTY it attaches to.
vi.mock("@/components/terminal/terminal-view", () => ({
  TerminalView: ({
    terminalId,
    attach,
    spawnOnMissing,
    keybarVisible,
  }: {
    terminalId: string
    attach?: boolean
    spawnOnMissing?: boolean
    keybarVisible?: boolean
  }) => (
    <div
      data-testid="terminal-view"
      data-terminal-id={terminalId}
      data-attach={String(attach)}
      data-spawn={String(spawnOnMissing)}
      data-keybar={String(keybarVisible)}
    />
  ),
}))

const AUTH_URL = "https://auth.example.test/oauth/authorize?state=abc"
const DEVICE_URL = "https://auth.example.test/device"

const BROWSER: SignInInteraction = { type: "browser", url: AUTH_URL }
const DEVICE: SignInInteraction = {
  type: "device_code",
  url: DEVICE_URL,
  user_code: "ABCD-1234",
}
const PASTE: SignInInteraction = { type: "paste_code", url: AUTH_URL }
const TERMINAL: SignInInteraction = {
  type: "terminal",
  command: "pi auth login anthropic --no-browser",
  asks: true,
}

function waiting(
  interaction: SignInInteraction,
  instance = "codex"
): SignInFlow {
  return { instance, phase: "waiting", interaction }
}

function snapshot(
  instance: string,
  auth: ReadinessSnapshot["auth"]
): ReadinessSnapshot {
  return {
    instance,
    launch: { type: "ready" },
    auth,
    install: { type: "idle" },
  }
}

let listeners: ((flow: SignInFlow) => void)[] = []

/** A flow pushed by the backend, as the `agent-sign-in-flow` event. */
function push(flow: SignInFlow) {
  act(() => {
    for (const listener of [...listeners]) listener(flow)
  })
}

/** The connection is back; whatever was pushed meanwhile was missed. */
function reconnect() {
  act(() => vi.mocked(platform.onTransportReconnect).mock.lastCall?.[0]())
}

function never<T>(): Promise<T> {
  return new Promise<T>(() => {})
}

/** A parent that owns `open`, as the real callers do. */
function Harness({
  instance = "codex",
  name,
  closeWhenDone,
  onOpenChange,
  onSucceeded,
}: {
  instance?: string
  name?: string
  closeWhenDone?: boolean
  onOpenChange?: (open: boolean) => void
  onSucceeded?: () => void
}) {
  const [open, setOpen] = useState(true)
  return (
    <AgentSignInDialog
      instance={instance}
      name={name}
      open={open}
      closeWhenDone={closeWhenDone}
      onSucceeded={onSucceeded}
      onOpenChange={(next) => {
        onOpenChange?.(next)
        setOpen(next)
      }}
    />
  )
}

async function started(times = 1) {
  await waitFor(() => expect(startAgentSignIn).toHaveBeenCalledTimes(times))
}

const browserPane = () =>
  document.body.querySelector('[data-slot="sign-in-browser"]')

beforeEach(() => {
  listeners = []
  vi.mocked(subscribeAgentSignIn).mockImplementation((listener) => {
    listeners.push(listener)
    return () => {
      listeners = listeners.filter((l) => l !== listener)
    }
  })
  vi.mocked(cancelAgentSignIn).mockResolvedValue(undefined)
  vi.mocked(startAgentSignIn).mockImplementation(() => never())
  vi.mocked(submitAgentSignInCode).mockImplementation(() => never())
  vi.mocked(confirmAgentSignIn).mockImplementation(() => never())
  vi.mocked(refreshAgentReadiness).mockImplementation(() => never())
  vi.mocked(listAgentReadiness).mockResolvedValue([])
  vi.mocked(listSources).mockResolvedValue([])
  resetSourcesForTest()
  localStorage.clear()
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
  platform.isDesktop.mockReturnValue(false)
})

describe("AgentSignInDialog", () => {
  it("starts one sign-in when opened and shows progress", async () => {
    render(<Harness />)
    await started()
    expect(startAgentSignIn).toHaveBeenCalledWith("codex", undefined)
    expect(screen.getByText("starting")).toBeInTheDocument()
    expect(subscribeAgentSignIn).toHaveBeenCalled()
  })

  it("starts nothing while closed", async () => {
    render(
      <AgentSignInDialog instance="codex" open={false} onOpenChange={vi.fn()} />
    )
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(startAgentSignIn).not.toHaveBeenCalled()
    expect(subscribeAgentSignIn).not.toHaveBeenCalled()
  })

  it("browser: a page has a button for it, and opens nothing by itself", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const user = userEvent.setup()
    render(<Harness />)
    expect(await screen.findByText("browser.body")).toBeInTheDocument()
    expect(platform.openUrl).not.toHaveBeenCalled()
    // Hundreds of characters: copied, not shown.
    expect(screen.queryByText(AUTH_URL)).toBeNull()
    const button = screen.getByRole("link", { name: "openPage" })
    expect(button).toHaveAttribute("href", AUTH_URL)
    await user.click(button)
    expect(platform.openUrl).toHaveBeenCalledExactlyOnceWith(AUTH_URL)
    await user.click(screen.getByRole("button", { name: "copyLink" }))
    expect(copyTextToClipboard).toHaveBeenCalledWith(AUTH_URL)
  })

  it("browser: the desktop app opens the page once, and can again", async () => {
    platform.isDesktop.mockReturnValue(true)
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const view = render(<Harness />, { wrapper: StrictMode })
    expect(await screen.findByText("browser.body")).toBeInTheDocument()
    expect(
      screen.getByRole("link", { name: "browser.reopen" })
    ).toHaveAttribute("href", AUTH_URL)
    push(waiting(BROWSER))
    view.rerender(<Harness />)
    expect(platform.openUrl).toHaveBeenCalledExactlyOnceWith(AUTH_URL)
  })

  it("browser: is opened again when the user tries again", async () => {
    platform.isDesktop.mockReturnValue(true)
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const user = userEvent.setup()
    render(<Harness />)
    await screen.findByText("browser.body")
    push({ instance: "codex", phase: "failed", error: "no answer" })
    await user.click(screen.getByRole("button", { name: "tryAgain" }))
    await waitFor(() => expect(platform.openUrl).toHaveBeenCalledTimes(2))
  })

  it("device_code: one press copies the code and opens the page", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    const user = userEvent.setup()
    render(<Harness />)
    expect(await screen.findByText("ABCD-1234")).toBeInTheDocument()
    const both = screen.getByRole("link", { name: "deviceCode.copyAndOpen" })
    expect(both).toHaveAttribute("href", DEVICE_URL)
    await user.click(both)
    expect(copyTextToClipboard).toHaveBeenCalledWith("ABCD-1234")
    expect(platform.openUrl).toHaveBeenCalledExactlyOnceWith(DEVICE_URL)
  })

  it("device_code: only Codex's says to turn codes on in ChatGPT first", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE, "codex@work"))
    const codex = render(<Harness instance="codex@work" />)
    expect(await screen.findByText("deviceCode.codexHint")).toBeInTheDocument()
    codex.unmount()

    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE, "open_code"))
    render(<Harness instance="open_code" />)
    expect(await screen.findByText("ABCD-1234")).toBeInTheDocument()
    expect(screen.queryByText("deviceCode.codexHint")).toBeNull()
  })

  it("paste_code: sends the pasted code, then shows the outcome", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue({
      ...waiting(PASTE, "claude_code"),
      id: 7,
    })
    vi.mocked(submitAgentSignInCode).mockResolvedValue({
      instance: "claude_code",
      id: 7,
      phase: "verifying",
      interaction: PASTE,
    })
    const user = userEvent.setup()
    render(<Harness instance="claude_code" />)

    const input = await screen.findByLabelText("pasteCode.label")
    expect(screen.getByRole("link")).toHaveAttribute("href", AUTH_URL)
    const submit = screen.getByRole("button", { name: "pasteCode.submit" })
    expect(submit).toBeDisabled()

    await user.type(input, "  code#state  ")
    await user.click(submit)
    expect(submitAgentSignInCode).toHaveBeenCalledWith(
      "claude_code",
      7,
      "code#state"
    )
    expect(await screen.findByText("verifying")).toBeInTheDocument()

    push({ instance: "claude_code", id: 7, phase: "succeeded" })
    expect(screen.getByText("succeeded.title")).toBeInTheDocument()
  })

  it("paste_code: another link has an empty field for its code", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(PASTE, "antigravity"))
    const user = userEvent.setup()
    render(<Harness instance="antigravity" />)
    await user.type(await screen.findByLabelText("pasteCode.label"), "bad")
    const next = "https://auth.example.test/next"
    push({
      ...waiting({ type: "paste_code", url: next }, "antigravity"),
      error: "invalid code",
    })
    expect(screen.getByLabelText("pasteCode.label")).toHaveValue("")
    expect(screen.getByRole("alert")).toHaveTextContent("invalid code")
    expect(screen.getByRole("link")).toHaveAttribute("href", next)
  })

  it("paste_code: a code the backend rejects keeps the input with its error", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(PASTE, "claude_code"))
    vi.mocked(submitAgentSignInCode).mockResolvedValue({
      ...waiting(PASTE, "claude_code"),
      error: "That code didn't work",
    })
    const user = userEvent.setup()
    render(<Harness instance="claude_code" />)

    await user.type(await screen.findByLabelText("pasteCode.label"), "bad")
    await user.click(screen.getByRole("button", { name: "pasteCode.submit" }))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "That code didn't work"
    )
    expect(screen.getByLabelText("pasteCode.label")).toHaveValue("bad")
  })

  it("terminal: attaches to the backend's PTY and never spawns one", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(TERMINAL, "pi@work"))
    render(<Harness instance="pi@work" />)

    const view = await screen.findByTestId("terminal-view")
    expect(view).toHaveAttribute("data-terminal-id", "agent-sign-in-pi:work")
    expect(view).toHaveAttribute("data-attach", "true")
    expect(view).toHaveAttribute("data-spawn", "false")
    expect(view).toHaveAttribute("data-keybar", "false")
    expect(
      screen.getByText("pi auth login anthropic --no-browser")
    ).toBeInTheDocument()
    // The terminal is the method itself: no fallback to it.
    expect(screen.queryByText("otherWays")).toBeNull()
  })

  it("terminal: what it shows is a page to open, the terminal folded below", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(
      waiting({ type: "terminal", command: "copilot login" }, "copilot")
    )
    const user = userEvent.setup()
    render(<Harness instance="copilot" />)
    expect(await screen.findByText("terminal.starting")).toBeInTheDocument()
    expect(screen.queryByTestId("terminal-view")).toBeNull()

    push(
      waiting(
        {
          type: "terminal",
          command: "copilot login",
          url: DEVICE_URL,
          user_code: "ABCD-1234",
        },
        "copilot"
      )
    )
    expect(screen.getByText("ABCD-1234")).toBeInTheDocument()
    expect(screen.getByRole("link")).toHaveAttribute("href", DEVICE_URL)
    expect(screen.queryByTestId("terminal-view")).toBeNull()
    await user.click(screen.getByRole("button", { name: "terminal.show" }))
    expect(screen.getByTestId("terminal-view")).toBeInTheDocument()
  })

  it("terminal: the user says it is done only where Codeg can't tell", async () => {
    const flow = { ...waiting(TERMINAL, "gemini"), id: 7 }
    vi.mocked(startAgentSignIn).mockResolvedValue(flow)
    vi.mocked(confirmAgentSignIn).mockResolvedValue({
      instance: "gemini",
      id: 7,
      phase: "succeeded",
    })
    const onSucceeded = vi.fn()
    const user = userEvent.setup()
    render(<Harness instance="gemini" onSucceeded={onSucceeded} />)
    await screen.findByTestId("terminal-view")
    expect(screen.queryByRole("button", { name: "terminal.done" })).toBeNull()

    // The agent was left, and nothing says whether somebody signed in.
    push({
      ...flow,
      phase: "failed",
      failure: "cannot_tell",
      can_confirm: true,
    })
    expect(screen.getByText("failed.cannotTellTitle")).toBeInTheDocument()
    await user.click(screen.getByRole("button", { name: "terminal.done" }))
    expect(confirmAgentSignIn).toHaveBeenCalledWith("gemini", 7)
    expect(await screen.findByText("succeeded.title")).toBeInTheDocument()
    expect(onSucceeded).toHaveBeenCalledTimes(1)
  })

  it("says once that it succeeded, and whose account it is now", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const signedInTo = (account: string) => [
      { kind: "codex", sources: [{ id: "codex", account }] },
    ]
    useSourcesStore.setState({
      kinds: signedInTo("a@example.com"),
    } as never)
    vi.mocked(listSources).mockResolvedValue(
      signedInTo("b@example.com") as never
    )
    const onSucceeded = vi.fn()
    render(<Harness onSucceeded={onSucceeded} />)
    await screen.findByText("browser.body")
    expect(onSucceeded).not.toHaveBeenCalled()
    push({ instance: "codex", phase: "succeeded" })
    push({ instance: "codex", phase: "succeeded" })
    expect(onSucceeded).toHaveBeenCalledTimes(1)
    expect(await screen.findByText(/^succeeded\.changed /)).toHaveTextContent(
      '{"before":"a@example.com","now":"b@example.com"}'
    )
  })

  it("closes by itself where something waits for it", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const onOpenChange = vi.fn()
    render(<Harness closeWhenDone onOpenChange={onOpenChange} />)
    await screen.findByText("browser.body")
    push({ instance: "codex", phase: "succeeded" })
    expect(onOpenChange).not.toHaveBeenCalled()
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false), {
      timeout: 3_000,
    })
  })

  it("says whose sign-in it waits for, and can end that one", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue({
      instance: "claude_code@two",
      phase: "starting",
      waiting_for: { instance: "claude_code@one", id: 3 },
    })
    const user = userEvent.setup()
    render(<Harness instance="claude_code@two" />)
    expect(await screen.findByText(/^waitingFor /)).toHaveTextContent("one")
    await user.click(screen.getByRole("button", { name: "cancelOther" }))
    expect(cancelAgentSignIn).toHaveBeenCalledExactlyOnceWith(
      "claude_code@one",
      3
    )
  })

  it("turns on what is off, and starts again", async () => {
    vi.mocked(startAgentSignIn).mockRejectedValueOnce(new Error("disabled"))
    vi.mocked(listAgentReadiness).mockResolvedValue([
      {
        ...snapshot("codex", "unknown"),
        launch: { type: "blocked", reason: "disabled" },
      },
    ])
    vi.mocked(applyReadinessFix).mockResolvedValue(null)
    const user = userEvent.setup()
    render(<Harness />)
    await user.click(await screen.findByRole("button", { name: "turnOn" }))
    expect(applyReadinessFix).toHaveBeenCalledWith("codex", "enable")
    await started(2)
  })

  it("unknown: a neutral message and a way to close", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue({
      instance: "codex",
      phase: "waiting",
      interaction: { type: "carrier_pigeon", coop: "roof" },
    } as unknown as SignInFlow)
    const onOpenChange = vi.fn()
    const user = userEvent.setup()
    render(<Harness onOpenChange={onOpenChange} />)

    expect(await screen.findByText("unknown.title")).toBeInTheDocument()
    expect(screen.queryByText("useTerminal")).toBeNull()
    await user.click(screen.getByRole("button", { name: "cancel" }))
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it("switches method when the backend does, mid-way", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    render(<Harness />)
    expect(await screen.findByText("browser.body")).toBeInTheDocument()

    push(waiting(PASTE))
    expect(browserPane()).toBeNull()
    expect(screen.getByLabelText("pasteCode.label")).toBeInTheDocument()

    push(waiting(DEVICE))
    expect(screen.queryByLabelText("pasteCode.label")).toBeNull()
    expect(screen.getByText("ABCD-1234")).toBeInTheDocument()
  })

  it("ignores flows of other instances", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    render(<Harness />)
    await screen.findByText("browser.body")

    push({ instance: "codex@work", phase: "failed", error: "not mine" })
    expect(screen.getByText("browser.body")).toBeInTheDocument()
    expect(screen.queryByText("not mine")).toBeNull()
  })

  it("error: shows why, and starts again only when asked", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValueOnce({
      instance: "codex",
      phase: "failed",
      error: "Port 1455 is in use",
    })
    const user = userEvent.setup()
    render(<Harness />)

    expect(await screen.findByText("failed.title")).toBeInTheDocument()
    expect(screen.getByText("Port 1455 is in use")).toBeInTheDocument()
    await new Promise((resolve) => setTimeout(resolve, 20))
    expect(startAgentSignIn).toHaveBeenCalledTimes(1)

    await user.click(screen.getByRole("button", { name: "tryAgain" }))
    await started(2)
    expect(screen.getByText("starting")).toBeInTheDocument()
  })

  it("error: says in the user's language what Codeg has words for", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    render(<Harness />)
    await screen.findByText("ABCD-1234")
    const error = "the agent still reports being signed out"
    const flow = { instance: "codex", phase: "failed", error } as const
    push({ ...flow, failure: "still_signed_out" })
    expect(screen.getByText(/^failed\.still_signed_out /)).toBeInTheDocument()
    expect(screen.queryByText(error)).toBeNull()
  })

  it("error: names the agent that isn't installed, not the source", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue({
      instance: "antigravity",
      phase: "failed",
      error: "Codeg found no antigravity it can run",
      failure: "not_installed",
    })
    render(<Harness instance="antigravity" name="Follow the terminal" />)
    const said = await screen.findByText(/^failed\.not_installed /)
    expect(said).toHaveTextContent("Antigravity")
    expect(said).not.toHaveTextContent("Follow the terminal")
    expect(screen.getByRole("button", { name: "tryAgain" })).toBeInTheDocument()
  })

  // #1610: Codeg knows no command to sign a custom agent in with.
  describe("a custom agent", () => {
    const DROID = "custom:factory-droid"

    it("says how to sign in instead of starting one", async () => {
      const onSucceeded = vi.fn()
      const onOpenChange = vi.fn()
      vi.mocked(refreshAgentReadiness).mockResolvedValue([
        snapshot(DROID, "unknown"),
      ])
      const user = userEvent.setup()
      render(
        <Harness
          instance={DROID}
          onSucceeded={onSucceeded}
          onOpenChange={onOpenChange}
        />
      )
      expect(screen.getByText(/^ownCommand\.body /)).toBeInTheDocument()
      await new Promise((resolve) => setTimeout(resolve, 20))
      expect(startAgentSignIn).not.toHaveBeenCalled()
      expect(screen.queryByRole("button", { name: "tryAgain" })).toBeNull()

      // Whether it is signed in can't be told: the user's word counts.
      await user.click(screen.getByRole("button", { name: "terminal.done" }))
      await waitFor(() => expect(onSucceeded).toHaveBeenCalledTimes(1))
      expect(refreshAgentReadiness).toHaveBeenCalledWith(DROID)
      expect(onOpenChange).toHaveBeenCalledWith(false)
      expect(cancelAgentSignIn).not.toHaveBeenCalled()
    })

    it("stays open when it couldn't be looked at again", async () => {
      const onSucceeded = vi.fn()
      vi.mocked(refreshAgentReadiness).mockRejectedValue(new Error("offline"))
      const user = userEvent.setup()
      render(<Harness instance={DROID} onSucceeded={onSucceeded} />)
      await user.click(screen.getByRole("button", { name: "terminal.done" }))
      expect(await screen.findByRole("alert")).toHaveTextContent("offline")
      expect(onSucceeded).not.toHaveBeenCalled()
    })

    it("closed before the answer is not signed in", async () => {
      const onSucceeded = vi.fn()
      let answer: (snapshots: ReadinessSnapshot[]) => void = () => {}
      vi.mocked(refreshAgentReadiness).mockReturnValue(
        new Promise((resolve) => {
          answer = resolve
        })
      )
      const user = userEvent.setup()
      render(<Harness instance={DROID} onSucceeded={onSucceeded} />)
      await user.click(screen.getByRole("button", { name: "terminal.done" }))
      await user.click(screen.getByRole("button", { name: "close" }))
      await act(async () => answer([snapshot(DROID, "unknown")]))
      expect(onSucceeded).not.toHaveBeenCalled()
    })
  })

  it("error: a start request that fails shows its message", async () => {
    vi.mocked(startAgentSignIn).mockRejectedValueOnce(
      new Error("agent not installed")
    )
    render(<Harness />)
    expect(await screen.findByText("failed.title")).toBeInTheDocument()
    expect(screen.getByText("agent not installed")).toBeInTheDocument()
  })

  it("a finished flow stays finished when a late event arrives", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    render(<Harness />)
    await screen.findByText("ABCD-1234")

    push({ instance: "codex", phase: "succeeded" })
    push({ instance: "codex", phase: "verifying" })
    expect(screen.getByText("succeeded.title")).toBeInTheDocument()
  })

  it("cancel: its button ends the sign-in on screen", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue({
      ...waiting(BROWSER),
      id: 7,
    })
    const onOpenChange = vi.fn()
    const user = userEvent.setup()
    render(<Harness onOpenChange={onOpenChange} />)
    await screen.findByText("browser.body")

    await user.click(screen.getByRole("button", { name: "cancel" }))
    expect(onOpenChange).toHaveBeenCalledWith(false)
    await waitFor(() => expect(cancelAgentSignIn).toHaveBeenCalledTimes(1))
    expect(cancelAgentSignIn).toHaveBeenCalledWith("codex", 7)
  })

  it("goes on when the window is closed, and is joined when it is opened", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    const user = userEvent.setup()
    render(<Harness />)
    await screen.findByText("ABCD-1234")

    expect(isSignInWatched("codex")).toBe(true)
    await user.keyboard("{Escape}")
    await waitFor(() => expect(screen.queryByText("ABCD-1234")).toBeNull())
    // Whoever tells of it when it is done knows that nobody sees it here.
    expect(isSignInWatched("codex")).toBe(false)
    expect(cancelAgentSignIn).not.toHaveBeenCalled()

    // The backend answers with the one that goes on.
    render(<Harness />)
    expect(await screen.findByText("ABCD-1234")).toBeInTheDocument()
  })

  it("cancel: before the backend has answered, once it is known which", async () => {
    let answer: (flow: SignInFlow) => void = () => {}
    vi.mocked(startAgentSignIn).mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const user = userEvent.setup()
    render(<Harness />)
    await started()

    await user.click(screen.getByRole("button", { name: "cancel" }))
    expect(cancelAgentSignIn).not.toHaveBeenCalled()
    await act(async () =>
      answer({ instance: "codex", id: 7, phase: "starting" })
    )
    expect(cancelAgentSignIn).toHaveBeenCalledExactlyOnceWith("codex", 7)
  })

  it("shows a failure that was quicker than the answer to its start", async () => {
    let answer: (flow: SignInFlow) => void = () => {}
    vi.mocked(startAgentSignIn).mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    render(<Harness />)
    await started()
    push({ instance: "codex", id: 6, phase: "cancelled" })
    push({ instance: "codex", id: 7, phase: "failed", error: "port in use" })
    expect(screen.getByText("starting")).toBeInTheDocument()
    await act(async () =>
      answer({ instance: "codex", id: 7, phase: "starting" })
    )
    expect(screen.getByText("port in use")).toBeInTheDocument()
  })

  it("closing after success cancels nothing", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const user = userEvent.setup()
    render(<Harness />)
    await screen.findByText("browser.body")

    push({ instance: "codex", phase: "succeeded" })
    await user.click(screen.getByRole("button", { name: "done" }))
    await waitFor(() =>
      expect(screen.queryByText("succeeded.title")).toBeNull()
    )
    expect(cancelAgentSignIn).not.toHaveBeenCalled()
  })

  it("a cancelled tail from an earlier flow doesn't end the new one", async () => {
    render(<Harness />)
    await started()

    push({ instance: "codex", phase: "cancelled" })
    expect(screen.getByText("starting")).toBeInTheDocument()
    expect(screen.queryByText("cancelled.title")).toBeNull()
  })

  it("a cancel the backend reports after answering is shown, with a retry", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    render(<Harness />)
    await screen.findByText("browser.body")

    push({ instance: "codex", phase: "cancelled" })
    expect(screen.getByText("cancelled.title")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "tryAgain" })).toBeEnabled()
  })

  it("Use a terminal instead asks the backend for its terminal", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValueOnce(
      waiting(PASTE, "claude_code")
    )
    const user = userEvent.setup()
    render(<Harness instance="claude_code" />)

    await user.click(await screen.findByRole("button", { name: "otherWays" }))
    await user.click(await screen.findByText("useTerminal"))
    await started(2)
    expect(vi.mocked(startAgentSignIn).mock.calls[1]).toEqual([
      "claude_code",
      { type: "terminal", command: "" },
    ])
    expect(cancelAgentSignIn).not.toHaveBeenCalled()
  })

  it("Codex: Use a code instead asks the backend for a code, never a terminal", async () => {
    vi.mocked(startAgentSignIn)
      .mockResolvedValueOnce(waiting(BROWSER))
      .mockResolvedValueOnce(waiting(DEVICE))
    const user = userEvent.setup()
    render(<Harness />)

    await user.click(await screen.findByRole("button", { name: "otherWays" }))
    const code = await screen.findByText("useCode")
    expect(screen.queryByText("useTerminal")).toBeNull()
    await user.click(code)
    expect(await screen.findByText("ABCD-1234")).toBeInTheDocument()
    expect(vi.mocked(startAgentSignIn).mock.calls[1]).toEqual([
      "codex",
      { type: "device_code", url: "", user_code: "" },
    ])
    await waitFor(() => expect(screen.queryByText("useCode")).toBeNull())
    expect(screen.queryByText("otherWays")).toBeNull()
  })

  it("titles the dialog with the agent", async () => {
    render(<Harness instance="claude_code@work" />)
    await started()
    const title = within(screen.getByRole("dialog")).getByText(/^title /)
    expect(title).toHaveTextContent('{"agent":"Claude Code"}')
  })

  it("titles it with the given name instead", async () => {
    render(<Harness instance="claude_code@work" name="Work" />)
    await started()
    const title = within(screen.getByRole("dialog")).getByText(/^title /)
    expect(title).toHaveTextContent('{"agent":"Work"}')
  })
})

// What was pushed while a phone's page was suspended never reaches it.
describe("AgentSignInDialog after the connection was gone", () => {
  it("shows a sign-in that went through meanwhile as done", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    vi.mocked(getAgentSignIn).mockResolvedValue({
      instance: "codex",
      phase: "succeeded",
    })
    const onSucceeded = vi.fn()
    const user = userEvent.setup()
    render(<Harness onSucceeded={onSucceeded} />)
    await screen.findByText("ABCD-1234")

    reconnect()
    expect(await screen.findByText("succeeded.title")).toBeInTheDocument()
    expect(getAgentSignIn).toHaveBeenCalledWith("codex")
    expect(onSucceeded).toHaveBeenCalledTimes(1)
    await user.click(screen.getByRole("button", { name: "done" }))
    expect(cancelAgentSignIn).not.toHaveBeenCalled()
  })

  it("shows the code that came meanwhile, and one that is asked for again", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue({
      instance: "claude_code",
      phase: "starting",
    })
    vi.mocked(getAgentSignIn).mockResolvedValue(waiting(PASTE, "claude_code"))
    render(<Harness instance="claude_code" />)
    await started()
    await act(async () => {})
    reconnect()
    expect(await screen.findByLabelText("pasteCode.label")).toBeInTheDocument()

    push({ instance: "claude_code", phase: "verifying", interaction: PASTE })
    vi.mocked(getAgentSignIn).mockResolvedValue({
      ...waiting(PASTE, "claude_code"),
      error: "That code didn't work",
    })
    reconnect()
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "That code didn't work"
    )
  })

  it("goes by an event that is newer than the answer", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(PASTE))
    let answer: (flow: SignInFlow) => void = () => {}
    vi.mocked(getAgentSignIn).mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    render(<Harness />)
    await screen.findByLabelText("pasteCode.label")
    reconnect()
    push({ instance: "codex", phase: "verifying", interaction: PASTE })
    await act(async () => answer(waiting(PASTE)))
    expect(screen.getByText("verifying")).toBeInTheDocument()
  })

  it("asks nothing before its own start is answered", async () => {
    render(<Harness />)
    await started()
    reconnect()
    expect(getAgentSignIn).not.toHaveBeenCalled()
  })

  it("is over when the backend no longer knows of it", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    vi.mocked(getAgentSignIn).mockResolvedValue(null)
    render(<Harness />)
    await screen.findByText("ABCD-1234")
    reconnect()
    expect(await screen.findByText("cancelled.title")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "tryAgain" })).toBeEnabled()
  })
})

describe("AgentSignInDialog on the phone", () => {
  it("shows a device code without any browser prompt", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    render(
      <MobileUiProvider>
        <Harness />
      </MobileUiProvider>
    )
    expect(await screen.findByText("ABCD-1234")).toBeInTheDocument()
    expect(screen.getByRole("link")).toHaveAttribute("href", DEVICE_URL)
    expect(browserPane()).toBeNull()
  })

  it("leads with the page to open and the code to paste back", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(PASTE))
    render(
      <MobileUiProvider>
        <Harness />
      </MobileUiProvider>
    )
    expect(await screen.findByLabelText("pasteCode.label")).toBeInTheDocument()
    expect(screen.getByRole("link")).toHaveAttribute("href", AUTH_URL)
    expect(browserPane()).toBeNull()
    // The method is the backend's to pick for a remote client: none asked for.
    expect(startAgentSignIn).toHaveBeenCalledWith("codex", undefined)
  })

  it("gives the sign-in terminal the touch key bar", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(TERMINAL, "pi"))
    render(
      <MobileUiProvider>
        <Harness instance="pi" />
      </MobileUiProvider>
    )
    expect(await screen.findByTestId("terminal-view")).toHaveAttribute(
      "data-keybar",
      "true"
    )
  })
})
