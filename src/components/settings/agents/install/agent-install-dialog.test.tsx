import { useState } from "react"
import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  notInstalled,
  ready,
} from "@/components/agents/readiness-row/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import type { InstallPlan } from "@/lib/api/agent-readiness"
import { copyTextToClipboard } from "@/lib/utils"

type GetPlan = (instance: AgentInstanceId) => Promise<InstallPlan>
type ApplyFix = (
  instance: AgentInstanceId,
  fix: ReadinessFix
) => Promise<ReadinessSnapshot>
type Cancel = (instance: AgentInstanceId) => Promise<ReadinessSnapshot>
type Subscribe = (cb: (snapshot: ReadinessSnapshot) => void) => () => void

const api = vi.hoisted(() => ({
  getAgentInstallPlan: vi.fn<GetPlan>(),
  listAgentReadiness: vi.fn<() => Promise<ReadinessSnapshot[]>>(),
  applyReadinessFix: vi.fn<ApplyFix>(),
  cancelAgentInstall: vi.fn<Cancel>(),
  subscribeAgentReadiness: vi.fn<Subscribe>(),
}))
const link = vi.hoisted(() => ({ isBack: () => {} }))

vi.mock("@/lib/api/agent-readiness", () => ({
  getAgentInstallPlan: api.getAgentInstallPlan,
  listAgentReadiness: api.listAgentReadiness,
  applyReadinessFix: api.applyReadinessFix,
  cancelAgentInstall: api.cancelAgentInstall,
  subscribeAgentReadiness: api.subscribeAgentReadiness,
}))

vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  onTransportReconnect: (callback: () => void) => {
    link.isBack = callback
    return () => {}
  },
}))

// Keep cn() real; only stub the clipboard write.
vi.mock("@/lib/utils", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/utils")>()),
  copyTextToClipboard: vi.fn().mockResolvedValue(true),
}))

import { AgentInstallDialog } from "./agent-install-dialog"

const PLAN: InstallPlan = {
  instance: "codex",
  route: "managed_download",
  version: "0.170.0",
  source: "https://releases.example.test/codex/channels/latest",
  directory: "/data/agent-runtimes/codex/0.170.0",
  sizeBytes: 50 * 1024 * 1024,
  prerequisites: [],
  command: "npm install -g @openai/codex@0.170.0",
}

const FAILED_LOG = [
  "downloading codex 0.170.0",
  "verifying",
  "error: checksum mismatch for codex-0.170.0.tar.gz",
  "",
].join("\n")

function installing(progress?: number): ReadinessSnapshot {
  return { ...notInstalled("codex"), install: { type: "installing", progress } }
}

function failed(log: string): ReadinessSnapshot {
  return { ...notInstalled("codex"), install: { type: "failed", log } }
}

let listeners: ((snapshot: ReadinessSnapshot) => void)[] = []

/** A snapshot pushed by the backend, as the readiness event. */
function emit(snapshot: ReadinessSnapshot) {
  act(() => {
    for (const listener of [...listeners]) listener(snapshot)
  })
}

interface HarnessProps {
  instance?: AgentInstanceId
  onOpenChange?: (open: boolean) => void
  onChooseBinary?: () => void
  onSnapshot?: (snapshot: ReadinessSnapshot) => void
}

/** A parent that owns `open`, as the real callers do. */
function Harness({
  instance = "codex",
  onOpenChange,
  onChooseBinary,
  onSnapshot,
}: HarnessProps) {
  const [open, setOpen] = useState(true)
  return (
    <AgentInstallDialog
      instance={instance}
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        onOpenChange?.(next)
      }}
      onChooseBinary={onChooseBinary}
      onSnapshot={onSnapshot}
    />
  )
}

function renderDialog(props: HarnessProps = {}, phone = false) {
  const harness = <Harness {...props} />
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages} timeZone="UTC">
      {phone ? <MobileUiProvider>{harness}</MobileUiProvider> : harness}
    </NextIntlClientProvider>
  )
}

/** The dialog, once its plan has loaded. */
async function openedDialog(name = "Install Codex") {
  const dialog = await screen.findByRole("dialog", { name })
  await within(dialog).findByText("Method")
  return dialog
}

function button(dialog: HTMLElement, name: string) {
  return within(dialog).getByRole("button", { name })
}

beforeEach(() => {
  vi.clearAllMocks()
  listeners = []
  api.getAgentInstallPlan.mockResolvedValue(PLAN)
  api.subscribeAgentReadiness.mockImplementation((cb) => {
    listeners.push(cb)
    return () => {
      listeners = listeners.filter((listener) => listener !== cb)
    }
  })
})
afterEach(() => {
  cleanup()
})

describe("AgentInstallDialog plan", () => {
  it("explains what it installs before installing anything", async () => {
    renderDialog()
    const dialog = await openedDialog()
    expect(within(dialog).getByText("0.170.0")).toBeInTheDocument()
    expect(dialog).toHaveTextContent("Download from the vendor")
    expect(dialog).toHaveTextContent(PLAN.source)
    expect(dialog).toHaveTextContent(PLAN.directory)
    expect(dialog).toHaveTextContent("Size")
    expect(dialog).toHaveTextContent("50 MB")
    expect(dialog).toHaveTextContent("npm install -g @openai/codex@0.170.0")
    expect(api.getAgentInstallPlan).toHaveBeenCalledWith("codex")
    expect(button(dialog, "Install")).toBeEnabled()
    expect(api.applyReadinessFix).not.toHaveBeenCalled()
  })

  it("leaves the size out when it isn't known", async () => {
    api.getAgentInstallPlan.mockResolvedValue({
      ...PLAN,
      sizeBytes: null,
      command: null,
    })
    renderDialog()
    const dialog = await openedDialog()
    expect(dialog).toHaveTextContent(PLAN.directory)
    expect(within(dialog).queryByText("Size")).toBeNull()
    expect(
      within(dialog).queryByRole("button", { name: "Copy command" })
    ).toBeNull()
  })

  it("copies the equivalent command", async () => {
    renderDialog()
    const dialog = await openedDialog()
    await userEvent.click(button(dialog, "Copy command"))
    expect(copyTextToClipboard).toHaveBeenCalledWith(PLAN.command)
    expect(
      await within(dialog).findByRole("button", { name: "Copied" })
    ).toBeInTheDocument()
  })

  it("blocks Install until a missing prerequisite is fixed", async () => {
    const piPlan: InstallPlan = { ...PLAN, instance: "pi", route: "npm" }
    api.getAgentInstallPlan
      .mockResolvedValueOnce({
        ...piPlan,
        prerequisites: [
          { name: "Node.js", met: false, fix: "install_runtime" },
          { name: "tar", met: true },
        ],
      })
      .mockResolvedValueOnce({
        ...piPlan,
        prerequisites: [
          { name: "Node.js", met: true },
          { name: "tar", met: true },
        ],
      })
    api.applyReadinessFix.mockResolvedValue(notInstalled("pi"))
    renderDialog({ instance: "pi" })
    const dialog = await openedDialog("Install Pi")

    expect(dialog).toHaveTextContent("npm package")
    expect(dialog).toHaveTextContent("Node.js: missing")
    expect(dialog).toHaveTextContent("tar: found")
    expect(button(dialog, "Install")).toBeDisabled()

    await userEvent.click(button(dialog, "Install Node.js"))
    expect(api.applyReadinessFix).toHaveBeenCalledWith("pi", "install_runtime")
    // The plan is read again: with Node.js there, Install unlocks.
    await waitFor(() => expect(button(dialog, "Install")).toBeEnabled())
    expect(api.getAgentInstallPlan).toHaveBeenCalledTimes(2)
    expect(dialog).toHaveTextContent("Node.js: found")
  })

  it("asks the user to install a prerequisite Codeg can't fix", async () => {
    api.getAgentInstallPlan.mockResolvedValue({
      ...PLAN,
      prerequisites: [{ name: "glibc 2.28", met: false }],
    })
    renderDialog()
    const dialog = await openedDialog()
    expect(dialog).toHaveTextContent("Install glibc 2.28, then check again.")
    expect(button(dialog, "Install")).toBeDisabled()
    await userEvent.click(button(dialog, "Check again"))
    await waitFor(() =>
      expect(api.getAgentInstallPlan).toHaveBeenCalledTimes(2)
    )
  })

  it("says why the plan couldn't be read and reads it again", async () => {
    api.getAgentInstallPlan
      .mockRejectedValueOnce(new Error("catalog unavailable"))
      .mockResolvedValueOnce(PLAN)
    renderDialog()
    const dialog = await screen.findByRole("dialog", { name: "Install Codex" })
    expect(
      await within(dialog).findByText(
        "Couldn't work out what to install: catalog unavailable"
      )
    ).toBeInTheDocument()
    expect(button(dialog, "Install")).toBeDisabled()
    await userEvent.click(button(dialog, "Try again"))
    await waitFor(() => expect(button(dialog, "Install")).toBeEnabled())
  })

  it("shows the ways without the maker's host when the plan couldn't be read", async () => {
    api.getAgentInstallPlan.mockRejectedValue(new Error("host unreachable"))
    const onChooseBinary = vi.fn()
    renderDialog({ onChooseBinary })
    const dialog = await screen.findByRole("dialog", { name: "Install Codex" })
    await within(dialog).findByRole("alert")
    expect(dialog).toHaveTextContent("Or run it yourself:")
    await userEvent.click(button(dialog, "Copy command"))
    expect(copyTextToClipboard).toHaveBeenCalledWith(
      "npm install -g @openai/codex"
    )
    await userEvent.click(button(dialog, "Choose an installed binary…"))
    expect(onChooseBinary).toHaveBeenCalledTimes(1)
  })

  it("names no command it doesn't know", async () => {
    api.getAgentInstallPlan.mockRejectedValue(new Error("no answer"))
    renderDialog({ instance: "gemini" })
    await screen.findByRole("alert")
    expect(screen.queryByRole("button", { name: "Copy command" })).toBeNull()
  })
})

describe("AgentInstallDialog install", () => {
  it("shows the snapshot's progress, then success", async () => {
    const onSnapshot = vi.fn()
    api.applyReadinessFix.mockResolvedValue(installing(5))
    renderDialog({ onSnapshot })
    const dialog = await openedDialog()

    // News from before Install was pressed isn't about this install.
    emit(failed("an older attempt"))
    expect(dialog).not.toHaveTextContent("The install didn't finish")

    await userEvent.click(button(dialog, "Install"))
    expect(api.applyReadinessFix).toHaveBeenCalledWith("codex", "install")
    expect(
      await within(dialog).findByText("Installing… 5%")
    ).toBeInTheDocument()
    expect(onSnapshot).toHaveBeenCalledWith(installing(5))

    emit(installing(40))
    expect(
      await within(dialog).findByText("Installing… 40%")
    ).toBeInTheDocument()
    expect(
      within(dialog).getByRole("progressbar", { name: "Installing… 40%" })
    ).toBeInTheDocument()

    emit(ready("codex"))
    expect(
      await within(dialog).findByText("Codex is installed.")
    ).toBeInTheDocument()
    await userEvent.click(button(dialog, "Done"))
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("reads how it went on while the connection was gone", async () => {
    api.applyReadinessFix.mockResolvedValue(installing(5))
    renderDialog()
    const dialog = await openedDialog()
    // Nothing is being installed yet.
    act(() => link.isBack())
    expect(api.listAgentReadiness).not.toHaveBeenCalled()

    await userEvent.click(button(dialog, "Install"))
    await within(dialog).findByText("Installing… 5%")
    api.listAgentReadiness.mockResolvedValue([ready("pi"), installing(60)])
    act(() => link.isBack())
    expect(
      await within(dialog).findByText("Installing… 60%")
    ).toBeInTheDocument()

    // An event that comes before the answer is newer than it.
    let answer: (list: ReadinessSnapshot[]) => void = () => {}
    api.listAgentReadiness.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    act(() => link.isBack())
    emit(installing(80))
    await act(async () => answer([installing(70)]))
    expect(within(dialog).getByText("Installing… 80%")).toBeInTheDocument()

    api.listAgentReadiness.mockResolvedValue([ready("codex")])
    act(() => link.isBack())
    expect(
      await within(dialog).findByText("Codex is installed.")
    ).toBeInTheDocument()
  })

  it("keeps the install going when closed", async () => {
    const onOpenChange = vi.fn()
    api.applyReadinessFix.mockResolvedValue(installing())
    renderDialog({ onOpenChange })
    const dialog = await openedDialog()
    await userEvent.click(button(dialog, "Install"))
    expect(await within(dialog).findByText("Installing…")).toBeInTheDocument()
    expect(dialog).toHaveTextContent("You can close this window")

    // The footer's Close; the corner X is the other one.
    const [close] = within(dialog).getAllByRole("button", { name: "Close" })
    await userEvent.click(close)
    expect(onOpenChange).toHaveBeenCalledWith(false)
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
    // Nothing was asked to stop it.
    expect(api.applyReadinessFix).toHaveBeenCalledTimes(1)
  })

  it("cancels, then offers the install again", async () => {
    const running: ReadinessSnapshot = {
      ...notInstalled("codex"),
      install: {
        type: "installing",
        progress: 10,
        done: 20 * 1024 * 1024,
        total: 200 * 1024 * 1024,
        cancellable: true,
      },
    }
    api.applyReadinessFix.mockResolvedValue(running)
    api.cancelAgentInstall.mockResolvedValue(running)
    renderDialog()
    const dialog = await openedDialog()
    await userEvent.click(button(dialog, "Install"))
    expect(
      await within(dialog).findByText("Downloading… 20 / 200 MB")
    ).toBeInTheDocument()

    await userEvent.click(button(dialog, "Cancel install"))
    expect(api.cancelAgentInstall).toHaveBeenCalledWith("codex")
    // It cleans up first; the event says when it is over.
    emit(notInstalled("codex"))
    expect(await within(dialog).findByText("Method")).toBeInTheDocument()
    expect(dialog).not.toHaveTextContent("Codex is installed.")
    expect(within(dialog).queryByRole("alert")).toBeNull()
    expect(button(dialog, "Install")).toBeEnabled()
  })

  it("shows a failure's reason, its log and the way out", async () => {
    const onChooseBinary = vi.fn()
    api.applyReadinessFix.mockResolvedValue(installing(0))
    renderDialog({ onChooseBinary })
    const dialog = await openedDialog()
    await userEvent.click(button(dialog, "Install"))
    await within(dialog).findByText("Installing… 0%")

    emit(failed(FAILED_LOG))
    const alert = await within(dialog).findByRole("alert")
    expect(alert).toHaveTextContent("The install didn't finish")
    // The readable reason is the log's last line, not all of it.
    expect(alert).toHaveTextContent(
      "error: checksum mismatch for codex-0.170.0.tar.gz"
    )
    expect(alert).not.toHaveTextContent("downloading codex")

    await userEvent.click(button(dialog, "Copy log"))
    expect(copyTextToClipboard).toHaveBeenCalledWith(FAILED_LOG)

    await userEvent.click(button(dialog, "Copy command"))
    expect(copyTextToClipboard).toHaveBeenLastCalledWith(PLAN.command)

    await userEvent.click(button(dialog, "Choose an installed binary…"))
    expect(onChooseBinary).toHaveBeenCalledTimes(1)

    await userEvent.click(button(dialog, "Retry"))
    await waitFor(() => expect(api.applyReadinessFix).toHaveBeenCalledTimes(2))
    expect(
      await within(dialog).findByText("Installing… 0%")
    ).toBeInTheDocument()
  })

  it("shows why the install couldn't start", async () => {
    api.applyReadinessFix.mockRejectedValue(new Error("disk full"))
    renderDialog({ onChooseBinary: () => {} })
    const dialog = await openedDialog()
    await userEvent.click(button(dialog, "Install"))
    expect(
      await within(dialog).findByText("Couldn't start the install: disk full")
    ).toBeInTheDocument()
    // No log to copy: the install never ran.
    expect(
      within(dialog).queryByRole("button", { name: "Copy log" })
    ).toBeNull()
  })

  it("offers no binary choice when the caller has none", async () => {
    api.applyReadinessFix.mockResolvedValue(failed(FAILED_LOG))
    renderDialog()
    const dialog = await openedDialog()
    await userEvent.click(button(dialog, "Install"))
    await within(dialog).findByText("The install didn't finish")
    expect(
      within(dialog).queryByRole("button", {
        name: "Choose an installed binary…",
      })
    ).toBeNull()
  })

  it("points at no log when the log is blank", async () => {
    api.applyReadinessFix.mockResolvedValue(failed(" \n\n  \n"))
    renderDialog({ onChooseBinary: () => {} })
    const dialog = await openedDialog()
    await userEvent.click(button(dialog, "Install"))
    const alert = await within(dialog).findByRole("alert")
    expect(alert).toHaveTextContent("The install didn't finish")
    // Nothing to copy, so nothing says to copy it.
    expect(
      within(dialog).queryByRole("button", { name: "Copy log" })
    ).toBeNull()
    expect(dialog).not.toHaveTextContent("Copy the log")
    // The other ways out stay.
    expect(button(dialog, "Choose an installed binary…")).toBeInTheDocument()
    expect(button(dialog, "Retry")).toBeInTheDocument()
  })
})

// The phone UI (`/mobile`) shows the same dialog.
describe("AgentInstallDialog on the phone UI", () => {
  it("renders the plan and installs", async () => {
    api.applyReadinessFix.mockResolvedValue(installing(10))
    renderDialog({}, true)
    const dialog = await openedDialog()
    expect(dialog).toHaveTextContent(PLAN.directory)
    await userEvent.click(button(dialog, "Install"))
    expect(
      await within(dialog).findByText("Installing… 10%")
    ).toBeInTheDocument()
  })
})
