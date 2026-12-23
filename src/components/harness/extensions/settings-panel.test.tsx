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
vi.mock("@/components/extensions/settings-form", () => ({
  ExtensionSettingsForm: ({
    instance,
    onCancel,
    emptyText,
  }: {
    instance: string
    onCancel?: () => void
    emptyText?: string
  }) => (
    <div data-testid="settings-form">
      {instance}
      {emptyText && <p data-testid="empty-text">{emptyText}</p>}
      {onCancel && (
        <button type="button" onClick={onCancel}>
          form-close
        </button>
      )}
    </div>
  ),
}))

import { resetExtensionsEnabled } from "@/lib/extensions/experimental"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  appCommandError,
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { ExtensionListItem } from "@/lib/extensions/types.gen"
import { ExtensionSettingsPanel } from "./settings-panel"
import { listItem, m, Providers } from "./test-fixtures"

let backend: MockTransport

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  // The switch as the window's ExtensionsSync mirrors it.
  useExtensionsStore.setState({ enabled: true })
  for (const fn of Object.values(toasts)) fn.mockReset()
  backend = createMockTransport({ mode: "remote" })
  backend.answer("get_experimental_settings", { extensions: true })
  backend.answer("extensions_list", [])
})

afterEach(() => {
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

function renderPanel(item: ExtensionListItem) {
  return render(
    <Providers>
      <ExtensionSettingsPanel item={item} />
    </Providers>
  )
}

describe("harness settings panel", () => {
  it("shows the settings form for the extension, with nothing to close", async () => {
    renderPanel(listItem())

    expect(await screen.findByTestId("settings-form")).toHaveTextContent(
      "acme.board"
    )
    // A tab, not a dialog: the form keeps Save and Reset, and there is no
    // Cancel or Close to leave it by.
    expect(screen.queryByRole("button", { name: "form-close" })).toBeNull()
    expect(screen.queryByTestId("empty-text")).toBeNull()
    expect(screen.queryByText(m.settings.fromCodeg)).toBeNull()
  })

  it("says there is nothing else to set beside the permission switch", async () => {
    renderPanel(listItem({ autoAnswerPermissions: false }))
    expect(await screen.findByTestId("empty-text")).toHaveTextContent(
      m.settings.noOtherSettings
    )
  })

  it("shows the answer-permissions switch only when the grant allows it", async () => {
    const first = renderPanel(listItem())
    await screen.findByTestId("settings-form")
    expect(
      screen.queryByRole("switch", { name: m.settings.autoAnswer })
    ).toBeNull()
    first.unmount()

    renderPanel(listItem({ autoAnswerPermissions: true }))
    const toggle = await screen.findByRole("switch", {
      name: m.settings.autoAnswer,
    })
    expect(toggle).toBeChecked()
    expect(screen.getByText(m.settings.autoAnswerHint)).toBeInTheDocument()
    // Set apart as Codeg's own, not the extension's.
    expect(screen.getByText(m.settings.fromCodeg)).toBeInTheDocument()
  })

  it("turns automatic permission answers off", async () => {
    backend.answerOnce("extensions_set_auto_answer_permissions", null)
    backend.failOnce(
      "extensions_set_auto_answer_permissions",
      appCommandError("not_found", "no such extension")
    )
    renderPanel(listItem({ autoAnswerPermissions: true }))
    const user = userEvent.setup()

    const toggle = await screen.findByRole("switch", {
      name: m.settings.autoAnswer,
    })
    await user.click(toggle)
    await waitFor(() =>
      expect(
        backend.lastCall("extensions_set_auto_answer_permissions")?.args
      ).toEqual({ instance: "acme.board", enabled: false })
    )
    await waitFor(() => expect(toggle).not.toBeChecked())

    // A refused write puts the switch back and says why.
    await waitFor(() => expect(toggle).toBeEnabled())
    await user.click(toggle)
    await waitFor(() =>
      expect(toasts.error).toHaveBeenCalledWith(
        m.settings.autoAnswerFailed,
        expect.objectContaining({ description: "no such extension" })
      )
    )
    expect(toggle).not.toBeChecked()
  })

  it("offers to keep pages open only for an extension with a page", async () => {
    const first = renderPanel(listItem({ autoAnswerPermissions: true }))
    await screen.findByTestId("settings-form")
    expect(
      screen.queryByRole("switch", { name: m.settings.keepPages })
    ).toBeNull()
    first.unmount()

    renderPanel(listItem({ keepPagesAlive: false }))
    const toggle = await screen.findByRole("switch", {
      name: m.settings.keepPages,
    })
    expect(toggle).not.toBeChecked()
    expect(screen.getByText(m.settings.keepPagesHint)).toBeInTheDocument()
    // Codeg's own switch, alone here: the form has nothing else to set.
    expect(screen.getByText(m.settings.fromCodeg)).toBeInTheDocument()
    expect(screen.getByTestId("empty-text")).toHaveTextContent(
      m.settings.noOtherSettings
    )
    expect(
      screen.queryByRole("switch", { name: m.settings.autoAnswer })
    ).toBeNull()
  })

  it("keeps pages open once switched on, and says when it could not", async () => {
    backend.answerOnce("extensions_set_keep_pages_alive", null)
    backend.failOnce(
      "extensions_set_keep_pages_alive",
      appCommandError("not_found", "no such extension")
    )
    renderPanel(listItem({ keepPagesAlive: false }))
    const user = userEvent.setup()

    const toggle = await screen.findByRole("switch", {
      name: m.settings.keepPages,
    })
    await user.click(toggle)
    await waitFor(() =>
      expect(backend.lastCall("extensions_set_keep_pages_alive")?.args).toEqual(
        { instance: "acme.board", enabled: true }
      )
    )
    await waitFor(() => expect(toggle).toBeEnabled())
    expect(toggle).toBeChecked()

    await user.click(toggle)
    await waitFor(() =>
      expect(toasts.error).toHaveBeenCalledWith(
        m.settings.keepPagesFailed,
        expect.objectContaining({ description: "no such extension" })
      )
    )
    expect(toggle).toBeChecked()
  })
})
