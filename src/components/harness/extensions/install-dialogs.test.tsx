import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const toasts = vi.hoisted(() => ({
  success: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
  warning: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), toasts) }))

import { resetExtensionsEnabled } from "@/lib/extensions/experimental"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  appCommandError,
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { SourceSpec } from "@/lib/extensions/types.gen"
import { stagePreview } from "./extensions-state"
import { InstallPreviewDialog } from "./install-preview-dialog"
import { InstallFromSourceDialog } from "./install-source-dialog"
import { CONSENT, fill, listItem, m, Providers, staged } from "./test-fixtures"
import { UninstallExtensionDialog } from "./uninstall-dialog"

let backend: MockTransport

const NPM: SourceSpec = { kind: "npm", package: "@acme/board" }

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  // The switch as the window's ExtensionsSync mirrors it.
  useExtensionsStore.setState({ enabled: true })
  for (const fn of Object.values(toasts)) fn.mockReset()
  backend = createMockTransport({ mode: "web" })
  backend.answer("get_experimental_settings", { extensions: true })
  backend.answer("extensions_discard_preview", null)
})

afterEach(() => {
  vi.useRealTimers()
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

function renderSourceDialog() {
  const onPreviewed = vi.fn()
  const onOpenChange = vi.fn()
  const view = render(
    <Providers>
      <InstallFromSourceDialog
        open
        onOpenChange={onOpenChange}
        onPreviewed={onPreviewed}
      />
    </Providers>
  )
  return { onPreviewed, onOpenChange, ...view }
}

/** Type into the source box and let the pause pass. */
async function typeSource(value: string) {
  const input = screen.getByLabelText(m.install.sourceLabel)
  fireEvent.change(input, { target: { value } })
  await settle(400)
}

/** Let `ms` of fake time pass, then the promises it set off. */
async function settle(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
    for (let i = 0; i < 8; i++) await Promise.resolve()
  })
}

function renderPreview(response = staged()) {
  const onClose = vi.fn()
  const onInstalled = vi.fn()
  const view = render(
    <Providers>
      <InstallPreviewDialog
        staged={response}
        onClose={onClose}
        onInstalled={onInstalled}
      />
    </Providers>
  )
  return { onClose, onInstalled, ...view }
}

describe("harness install dialogs", () => {
  it("recognizes the source while typing without going online", async () => {
    vi.useFakeTimers()
    backend.answer("extensions_parse_source", NPM)
    renderSourceDialog()

    // Typing on: nothing is asked until the typing pauses.
    fireEvent.change(screen.getByLabelText(m.install.sourceLabel), {
      target: { value: "npm:@acme/bo" },
    })
    await settle(100)
    expect(backend.callsTo("extensions_parse_source")).toHaveLength(0)
    await typeSource("npm:@acme/board")

    expect(backend.callsTo("extensions_parse_source")).toEqual([
      expect.objectContaining({ args: { input: "npm:@acme/board" } }),
    ])
    // The recognized kind beside the box (the list of formats names it too).
    expect(screen.getAllByText(m.install.kinds.npm)).toHaveLength(2)
    expect(
      screen.getByText(fill(m.install.notes.npmTag, { tag: "latest" }))
    ).toBeInTheDocument()
    // Recognizing is offline: no preview, no download.
    expect(backend.callsTo("extensions_preview_install")).toHaveLength(0)
  })

  it("shows why a source cannot be previewed", async () => {
    vi.useFakeTimers()
    backend.answerOnce("extensions_parse_source", () => {
      throw appCommandError("invalid_input", "not a source: ??", {
        code: -32602,
        message: "not a source: ??",
      })
    })
    backend.answer("extensions_parse_source", NPM)
    backend.fail(
      "extensions_preview_install",
      appCommandError("invalid_input", "no codeg-extension.json", {
        code: -32602,
        message: "the package has no codeg-extension.json",
      })
    )
    const { onPreviewed } = renderSourceDialog()

    await typeSource("??")
    expect(screen.getByText("not a source: ??")).toBeInTheDocument()

    await typeSource("npm:@acme/not-an-extension")
    fireEvent.click(screen.getByRole("button", { name: m.install.preview }))
    await settle()
    expect(screen.getByText(m.install.previewFailed)).toBeInTheDocument()
    expect(
      screen.getByText("the package has no codeg-extension.json")
    ).toBeInTheDocument()
    expect(onPreviewed).not.toHaveBeenCalled()
  })

  it("previews and shows grants, high-impact abilities and the source label", async () => {
    vi.useFakeTimers()
    const response = staged({}, "p-shown")
    backend.answer("extensions_parse_source", NPM)
    backend.answer("extensions_preview_install", response)
    const { onPreviewed, unmount } = renderSourceDialog()

    await typeSource("npm:@acme/board")
    fireEvent.click(screen.getByRole("button", { name: m.install.preview }))
    await settle()
    expect(backend.lastCall("extensions_preview_install")?.args).toEqual({
      source: NPM,
    })
    expect(onPreviewed).toHaveBeenCalledWith(response)
    unmount()
    vi.useRealTimers()

    renderPreview(response)
    expect(
      await screen.findByText(fill(m.preview.title.install, { title: "Board" }))
    ).toBeInTheDocument()
    expect(
      screen.getByText(`${m.source.npm} · ${m.source.notReviewed}`)
    ).toBeInTheDocument()
    expect(screen.getByText(m.preview.runsCode.title)).toBeInTheDocument()
    for (const label of [
      m.highImpact.runsCode,
      m.highImpact.answersPermissions,
      m.highImpact.rewritesPrompts,
      m.highImpact.addsAgentTools,
    ]) {
      expect(screen.getByText(label)).toBeInTheDocument()
    }
    expect(
      screen.getByText(m.capabilities.conversationsRead)
    ).toBeInTheDocument()
    expect(screen.getByText(m.hooks.permission)).toBeInTheDocument()
    expect(
      screen.getByText(fill(m.preview.fingerprint, { hash: "7b1e…92aa" }))
    ).toBeInTheDocument()
  })

  it("installs with the preview's consent fingerprint", async () => {
    backend.answer("extensions_confirm_install", {
      id: "acme.board",
      version: "1.2.0",
      enabled: true,
      settingsNeedRepair: false,
    })
    const { onClose, onInstalled } = renderPreview(staged({}, "p-install"))
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: m.preview.confirm.install })
    )
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(backend.lastCall("extensions_confirm_install")?.args).toEqual({
      previewId: "p-install",
      consent: CONSENT,
    })
    expect(onInstalled).toHaveBeenCalledWith(
      expect.objectContaining({ id: "acme.board" })
    )
    expect(toasts.success).toHaveBeenCalledWith(
      fill(m.preview.installed, { title: "Board" })
    )
    // Installed: nothing is left to discard.
    expect(
      backend
        .callsTo("extensions_discard_preview")
        .filter((call) => call.args.previewId === "p-install")
    ).toHaveLength(0)
  })

  it("says in one message that an install waiting for its settings is ready once they are filled in", async () => {
    backend.answer("extensions_confirm_install", {
      id: "acme.board",
      version: "1.2.0",
      enabled: true,
      settingsNeedRepair: true,
    })
    const { onClose } = renderPreview(staged({}, "p-settings"))
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: m.preview.confirm.install })
    )
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(toasts.success).toHaveBeenCalledTimes(1)
    expect(toasts.success).toHaveBeenCalledWith(
      fill(m.preview.settingsNeedRepair, { title: "Board" })
    )
    expect(toasts.warning).not.toHaveBeenCalled()
  })

  it("discards the preview on cancel", async () => {
    const { onClose } = renderPreview(staged({}, "p-cancel"))
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: m.common.cancel })
    )
    expect(onClose).toHaveBeenCalled()
    await waitFor(() =>
      expect(backend.lastCall("extensions_discard_preview")?.args).toEqual({
        previewId: "p-cancel",
      })
    )
    expect(backend.callsTo("extensions_confirm_install")).toHaveLength(0)
  })

  it("offers preview again when the selector moved", async () => {
    const first = staged({}, "p-moved")
    const second = staged(
      { version: "1.2.1", consentSha256: "e".repeat(64) },
      "p-again"
    )
    backend.answerOnce("extensions_preview_install", first)
    backend.answerOnce("extensions_preview_install", second)
    backend.failOnce(
      "extensions_confirm_install",
      appCommandError("already_exists", "the source moved", {
        code: -32003,
        message: "npm:@acme/board now resolves to 1.2.1",
        data: { reason: "selectorMoved" },
      })
    )
    backend.answer("extensions_confirm_install", {
      id: "acme.board",
      version: "1.2.1",
      enabled: true,
      settingsNeedRepair: false,
    })
    // Staged the way the source dialog stages it, so "preview again"
    // knows what to ask.
    const result = await stagePreview({ kind: "source", spec: NPM })
    if (result.kind !== "staged") throw new Error("not staged")
    renderPreview(result.staged)
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: m.preview.confirm.install })
    )
    expect(
      await screen.findByText(m.preview.refused.selectorMoved)
    ).toBeInTheDocument()
    expect(
      screen.getByText("npm:@acme/board now resolves to 1.2.1")
    ).toBeInTheDocument()

    await user.click(screen.getByRole("button", { name: m.preview.repreview }))
    await waitFor(() =>
      expect(backend.callsTo("extensions_preview_install")).toHaveLength(2)
    )
    expect(backend.lastCall("extensions_preview_install")?.args).toEqual({
      source: NPM,
    })
    await waitFor(() =>
      expect(backend.lastCall("extensions_discard_preview")?.args).toEqual({
        previewId: "p-moved",
      })
    )

    await user.click(
      await screen.findByRole("button", { name: m.preview.confirm.install })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_confirm_install")?.args).toEqual({
        previewId: "p-again",
        consent: "e".repeat(64),
      })
    )
  })

  it("shows the grant changes of an update and asks to agree again", async () => {
    renderPreview(
      staged({
        grants: {
          format: 1,
          capabilities: ["conversations:read"],
          hooks: ["prompt.before"],
        },
        existing: {
          version: "1.1.0",
          source: {
            kind: "npm",
            spec: "npm:@acme/board",
            resolved: "@acme/board@1.1.0",
            official: false,
          },
          change: "update",
        },
        grantChanges: {
          added: [{ kind: "hook", event: "prompt.before" }],
          removed: [{ kind: "capability", capability: "notify" }],
          changed: [],
          newHighImpact: ["rewritesPrompts"],
        },
      })
    )

    expect(
      await screen.findByText(fill(m.preview.title.update, { title: "Board" }))
    ).toBeInTheDocument()
    expect(screen.getByText(m.preview.agreeAgain)).toBeInTheDocument()
    expect(
      screen.getByText(
        fill(m.preview.versionChange, { from: "1.1.0", to: "1.2.0" })
      )
    ).toBeInTheDocument()
    expect(screen.getByText(m.grantChanges.added)).toBeInTheDocument()
    expect(screen.getByText(m.grantChanges.removed)).toBeInTheDocument()
    expect(screen.getByText(m.capabilities.notify)).toHaveClass("line-through")
    expect(screen.getByText(m.grantChanges.newHighImpact)).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: m.preview.confirm.update })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: m.preview.notNow })
    ).toBeInTheDocument()
  })

  it("shows the old and new source when replacing a source", async () => {
    renderPreview(
      staged({
        source: {
          kind: "github",
          spec: "github:acme/board#main",
          resolved: "9c1e2f0",
          official: false,
        },
        existing: {
          version: "1.1.0",
          source: {
            kind: "index",
            spec: "acme.board@1.1.0",
            index: "ACME",
            official: false,
          },
          change: "replaceSource",
        },
      })
    )

    expect(
      await screen.findByText(
        fill(m.preview.title.replaceSource, { title: "Board" })
      )
    ).toBeInTheDocument()
    expect(screen.getByText(m.preview.replace.from)).toBeInTheDocument()
    expect(screen.getByText(m.preview.replace.to)).toBeInTheDocument()
    expect(
      screen.getByText(
        `${fill(m.source.index, { name: "ACME" })} · ${m.source.notReviewed}`
      )
    ).toBeInTheDocument()
    expect(
      screen.getByText(`${m.source.github} · ${m.source.notReviewed}`)
    ).toBeInTheDocument()
    expect(screen.getByText(m.preview.replace.keeps)).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: m.preview.confirm.replaceSource })
    ).toBeInTheDocument()
  })

  it("uninstalls and says what goes with it", async () => {
    backend.answer("extensions_uninstall", { removed: true })
    const onClose = vi.fn()
    render(
      <Providers>
        <UninstallExtensionDialog
          item={listItem()}
          dataBytes={12 * 1024}
          onClose={onClose}
        />
      </Providers>
    )

    expect(
      await screen.findByText(fill(m.uninstall.title, { title: "Board" }))
    ).toBeInTheDocument()
    expect(
      screen.getByText(fill(m.uninstall.removesWithSize, { size: "12 KB" }))
    ).toBeInTheDocument()
    expect(screen.getByText(m.uninstall.afterwards)).toBeInTheDocument()

    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: m.uninstall.confirm }))
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(backend.lastCall("extensions_uninstall")?.args).toEqual({
      id: "acme.board",
    })
  })
})
