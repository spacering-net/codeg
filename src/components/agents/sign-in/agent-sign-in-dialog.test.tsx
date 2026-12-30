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
  getAgentSignIn,
  startAgentSignIn,
  submitAgentSignInCode,
  subscribeAgentSignIn,
} from "@/lib/api/agent-auth"
import { refreshAgentReadiness } from "@/lib/api/agent-readiness"
import { copyTextToClipboard } from "@/lib/utils"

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
  onOpenChange,
  onSucceeded,
}: {
  instance?: string
  name?: string
  onOpenChange?: (open: boolean) => void
  onSucceeded?: () => void
}) {
  const [open, setOpen] = useState(true)
  return (
    <AgentSignInDialog
      instance={instance}
      name={name}
      open={open}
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
  vi.mocked(refreshAgentReadiness).mockImplementation(() => never())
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
    expect(await screen.findByText("browser.bodyWeb")).toBeInTheDocument()
    expect(screen.queryByText("browser.body")).toBeNull()
    expect(screen.queryByText("browser.fallback")).toBeNull()
    expect(platform.openUrl).not.toHaveBeenCalled()
    const button = screen.getByRole("link", { name: "browser.open" })
    expect(button).toHaveAttribute("href", AUTH_URL)
    await user.click(button)
    expect(platform.openUrl).toHaveBeenCalledExactlyOnceWith(AUTH_URL)
  })

  it("browser: the desktop app opens the page once, and links it", async () => {
    platform.isDesktop.mockReturnValue(true)
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const view = render(<Harness />, { wrapper: StrictMode })
    expect(await screen.findByText("browser.body")).toBeInTheDocument()
    expect(screen.getByRole("link")).toHaveAttribute("href", AUTH_URL)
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

  it("device_code: shows the code large with a copy button and the page", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    const user = userEvent.setup()
    render(<Harness />)
    expect(await screen.findByText("ABCD-1234")).toBeInTheDocument()
    expect(screen.getByRole("link")).toHaveAttribute("href", DEVICE_URL)

    await user.click(screen.getByRole("button", { name: "deviceCode.copy" }))
    expect(copyTextToClipboard).toHaveBeenCalledWith("ABCD-1234")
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
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(PASTE, "claude_code"))
    vi.mocked(submitAgentSignInCode).mockResolvedValue({
      instance: "claude_code",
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
      "code#state"
    )
    expect(await screen.findByText("verifying")).toBeInTheDocument()

    push({ instance: "claude_code", phase: "succeeded" })
    expect(screen.getByText("succeeded.title")).toBeInTheDocument()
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

  it.each([
    ["device_code", DEVICE, DEVICE_URL],
    ["paste_code", PASTE, AUTH_URL],
  ] as const)(
    "%s (a remote client's method) renders no browser prompt",
    async (_name, interaction, url) => {
      vi.mocked(startAgentSignIn).mockResolvedValue(waiting(interaction))
      render(<Harness />)
      await screen.findByText(url)
      expect(browserPane()).toBeNull()
      expect(screen.queryByText("browser.title")).toBeNull()
      expect(screen.queryByText("browser.fallback")).toBeNull()
    }
  )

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
    expect(screen.queryByText("useTerminal")).toBeNull()
  })

  it("terminal: I'm done re-detects and shows the sign-in", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(TERMINAL, "pi"))
    vi.mocked(refreshAgentReadiness).mockResolvedValue([
      snapshot("codex", "signed_out"),
      snapshot("pi", "signed_in"),
    ])
    const user = userEvent.setup()
    render(<Harness instance="pi" />)

    await user.click(
      await screen.findByRole("button", { name: "terminal.done" })
    )
    expect(refreshAgentReadiness).toHaveBeenCalledWith("pi")
    expect(await screen.findByText("succeeded.title")).toBeInTheDocument()
    expect(screen.queryByTestId("terminal-view")).toBeNull()
  })

  it("says once that it succeeded, however that was found out", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const onSucceeded = vi.fn()
    const flow = render(<Harness onSucceeded={onSucceeded} />)
    await screen.findByText("browser.title")
    expect(onSucceeded).not.toHaveBeenCalled()
    push({ instance: "codex", phase: "succeeded" })
    push({ instance: "codex", phase: "succeeded" })
    expect(onSucceeded).toHaveBeenCalledTimes(1)
    flow.unmount()

    onSucceeded.mockClear()
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(TERMINAL, "pi"))
    vi.mocked(refreshAgentReadiness).mockResolvedValue([
      snapshot("pi", "signed_in"),
    ])
    const user = userEvent.setup()
    render(<Harness instance="pi" onSucceeded={onSucceeded} />)
    await user.click(
      await screen.findByRole("button", { name: "terminal.done" })
    )
    await waitFor(() => expect(onSucceeded).toHaveBeenCalledTimes(1))
  })

  it("terminal: I'm done says not yet when signed out, never for unknown", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(TERMINAL, "pi"))
    vi.mocked(refreshAgentReadiness)
      .mockResolvedValueOnce([snapshot("pi", "signed_out")])
      .mockResolvedValueOnce([snapshot("pi", "unknown")])
    const user = userEvent.setup()
    render(<Harness instance="pi" />)

    const done = await screen.findByRole("button", { name: "terminal.done" })
    await user.click(done)
    expect(await screen.findByText("terminal.notYet")).toBeInTheDocument()

    await user.click(done)
    expect(await screen.findByText("terminal.cantTell")).toBeInTheDocument()
    expect(screen.queryByText("terminal.notYet")).toBeNull()
    expect(screen.queryByText("succeeded.title")).toBeNull()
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
    await user.click(screen.getByRole("button", { name: "close" }))
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it("switches method when the backend does, mid-way", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    render(<Harness />)
    expect(await screen.findByText("browser.title")).toBeInTheDocument()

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
    await screen.findByText("browser.title")

    push({ instance: "codex@work", phase: "failed", error: "not mine" })
    expect(screen.getByText("browser.title")).toBeInTheDocument()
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

  it("cancel: closing mid-way cancels the sign-in", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const onOpenChange = vi.fn()
    const user = userEvent.setup()
    render(<Harness onOpenChange={onOpenChange} />)

    await user.click(await screen.findByRole("button", { name: "cancel" }))
    expect(onOpenChange).toHaveBeenCalledWith(false)
    await waitFor(() => expect(cancelAgentSignIn).toHaveBeenCalledTimes(1))
    expect(cancelAgentSignIn).toHaveBeenCalledWith("codex")
  })

  it("cancel: Esc closes and cancels too", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(DEVICE))
    const user = userEvent.setup()
    render(<Harness />)
    await screen.findByText("ABCD-1234")

    await user.keyboard("{Escape}")
    await waitFor(() => expect(cancelAgentSignIn).toHaveBeenCalledWith("codex"))
  })

  it("cancel: closing before the backend answers still cancels", async () => {
    const user = userEvent.setup()
    render(<Harness />)
    await started()

    await user.click(screen.getByRole("button", { name: "cancel" }))
    await waitFor(() => expect(cancelAgentSignIn).toHaveBeenCalledWith("codex"))
  })

  it("closing after success cancels nothing", async () => {
    vi.mocked(startAgentSignIn).mockResolvedValue(waiting(BROWSER))
    const user = userEvent.setup()
    render(<Harness />)
    await screen.findByText("browser.title")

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
    await screen.findByText("browser.title")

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

    await user.click(await screen.findByRole("button", { name: "useTerminal" }))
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

    const code = await screen.findByRole("button", { name: "useCode" })
    expect(screen.queryByText("useTerminal")).toBeNull()
    await user.click(code)
    expect(await screen.findByText("ABCD-1234")).toBeInTheDocument()
    expect(vi.mocked(startAgentSignIn).mock.calls[1]).toEqual([
      "codex",
      { type: "device_code", url: "", user_code: "" },
    ])
    expect(screen.queryByText("useCode")).toBeNull()
    expect(screen.queryByText("useTerminal")).toBeNull()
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
