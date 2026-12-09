import { render, screen, waitFor } from "@testing-library/react"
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
  createMockTransport,
  type MockTransport,
  type MockTransportMode,
} from "@/lib/extensions/mock-transport"
import type { DevLinkResponse } from "@/lib/extensions/types.gen"
import { DevLinkDialog } from "./dev-link-dialog"
import { CONSENT, fill, m, previewOf, Providers } from "./test-fixtures"

let backend: MockTransport

const PATH = "/Users/dev/code/linear-board"

const consentRequired: DevLinkResponse = {
  kind: "consentRequired",
  preview: previewOf({
    id: "acme.linear",
    title: { en: "Linear" },
    source: { kind: "dev", spec: PATH, official: false },
    existing: {
      version: "1.1.0",
      source: {
        kind: "index",
        spec: "acme.linear@1.1.0",
        index: "ACME",
        official: false,
      },
      change: "reinstall",
    },
  }),
}

const linked: DevLinkResponse = {
  kind: "linked",
  instance: "dev:acme.linear",
  generation: 1,
  runtime: { kind: "starting" },
  pausedInstalled: true,
}

function setUp(mode: MockTransportMode) {
  backend = createMockTransport({ mode })
  backend.answer("get_experimental_settings", { extensions: true })
}

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  // The switch as the window's ExtensionsSync mirrors it.
  useExtensionsStore.setState({ enabled: true })
  setUp("tauri")
})

afterEach(() => {
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

function renderDialog(relink: { id: string; path: string } | null = null) {
  const onClose = vi.fn()
  render(
    <Providers>
      <DevLinkDialog relink={relink} onClose={onClose} />
    </Providers>
  )
  return { onClose }
}

describe("harness dev link dialog", () => {
  it("asks for consent before loading a folder and loads with it", async () => {
    backend.answerOnce("extensions_dev_link", consentRequired)
    backend.answerOnce("extensions_dev_link", linked)
    renderDialog()
    const user = userEvent.setup()

    await user.type(await screen.findByLabelText(m.dev.folder), PATH)
    await user.click(screen.getByRole("button", { name: m.dev.next }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_dev_link")?.args).toEqual({
        path: PATH,
        consent: null,
      })
    )

    // What it asks for, before anything runs.
    expect(
      await screen.findByText(
        fill(m.dev.trust, { instance: "dev:acme.linear" })
      )
    ).toBeInTheDocument()
    expect(
      screen.getByText(`${m.source.dev} · ${m.source.notReviewed}`)
    ).toBeInTheDocument()
    expect(
      screen.getByText(fill(m.dev.pausesInstalled, { version: "1.1.0" }))
    ).toBeInTheDocument()
    expect(screen.getByText(m.highImpact.runsCode)).toBeInTheDocument()

    await user.click(screen.getByRole("button", { name: m.dev.trustAndLoad }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_dev_link")?.args).toEqual({
        path: PATH,
        consent: CONSENT,
      })
    )
    expect(
      await screen.findByText(
        fill(m.dev.linked, { instance: "dev:acme.linear" })
      )
    ).toBeInTheDocument()
    expect(screen.getByText(m.dev.pausedNote)).toBeInTheDocument()
  })

  it("asks again when the grants changed after a reload", async () => {
    backend.answerOnce("extensions_dev_link", {
      kind: "consentRequired",
      preview: previewOf({
        id: "acme.linear",
        title: { en: "Linear" },
        source: { kind: "dev", spec: PATH, official: false },
        grantChanges: {
          added: [{ kind: "tool", id: "create-issue" }],
          removed: [],
          changed: [],
          newHighImpact: ["addsAgentTools"],
        },
      }),
    })
    backend.answerOnce("extensions_dev_link", linked)
    const { onClose } = renderDialog({ id: "acme.linear", path: PATH })
    const user = userEvent.setup()

    expect(await screen.findByText(m.dev.relinkTitle)).toBeInTheDocument()
    expect(backend.callsTo("extensions_dev_link")[0].args).toEqual({
      path: PATH,
      consent: null,
    })
    expect(
      await screen.findByText(fill(m.grants.toolItem, { id: "create-issue" }))
    ).toBeInTheDocument()
    expect(screen.getByText(m.dev.stoppedUntilConfirmed)).toBeInTheDocument()
    expect(
      screen.getByRole("button", { name: m.preview.notNow })
    ).toBeInTheDocument()

    await user.click(screen.getByRole("button", { name: m.dev.confirm }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_dev_link")?.args).toEqual({
        path: PATH,
        consent: CONSENT,
      })
    )
    await user.click(await screen.findByRole("button", { name: m.common.done }))
    expect(onClose).toHaveBeenCalled()
  })

  it("unlinks and says the installed copy resumes", async () => {
    backend.answerOnce("extensions_dev_link", consentRequired)
    backend.answer("extensions_dev_unlink", { unlinked: true })
    renderDialog({ id: "acme.linear", path: PATH })
    const user = userEvent.setup()

    await user.click(
      await screen.findByRole("button", { name: m.actions.unlink })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_dev_unlink")?.args).toEqual({
        id: "acme.linear",
      })
    )
    expect(await screen.findByText(m.dev.unlinkedResumes)).toBeInTheDocument()
  })

  it("takes a server path in a browser window", async () => {
    setUp("web")
    backend.answerOnce("extensions_dev_link", consentRequired)
    renderDialog()
    const user = userEvent.setup()

    // No native picker here: the path is the backend machine's.
    expect(await screen.findByText(m.dev.serverHint)).toBeInTheDocument()
    expect(screen.queryByText(m.dev.localHint)).toBeNull()
    await user.type(screen.getByLabelText(m.dev.folder), "/srv/exts/board")
    await user.click(screen.getByRole("button", { name: m.dev.next }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_dev_link")?.args).toEqual({
        path: "/srv/exts/board",
        consent: null,
      })
    )
  })
})
