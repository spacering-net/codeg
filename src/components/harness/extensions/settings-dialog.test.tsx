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
      <button type="button" onClick={onCancel}>
        form-close
      </button>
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
import { ExtensionSettingsDialog } from "./settings-dialog"
import { fill, listItem, m, Providers } from "./test-fixtures"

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

function renderDialog(item: ExtensionListItem) {
  const onClose = vi.fn()
  const view = render(
    <Providers>
      <ExtensionSettingsDialog item={item} onClose={onClose} />
    </Providers>
  )
  return { onClose, ...view }
}

describe("harness settings dialog", () => {
  it("shows the settings form for the extension", async () => {
    const { onClose } = renderDialog(listItem())

    expect(
      await screen.findByText(fill(m.settings.title, { title: "Board" }))
    ).toBeInTheDocument()
    expect(screen.getByTestId("settings-form")).toHaveTextContent("acme.board")
    // One row of buttons: the form's own. The frame adds no footer, so the
    // only other Close is the frame's header button.
    expect(
      screen.getAllByRole("button", { name: m.common.close })
    ).toHaveLength(1)
    expect(screen.queryByTestId("empty-text")).toBeNull()
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "form-close" }))
    expect(onClose).toHaveBeenCalled()
  })

  it("says there is nothing else to set beside the permission switch", async () => {
    renderDialog(listItem({ autoAnswerPermissions: false }))
    expect(await screen.findByTestId("empty-text")).toHaveTextContent(
      m.settings.noOtherSettings
    )
  })

  it("shows the answer-permissions switch only when the grant allows it", async () => {
    const first = renderDialog(listItem())
    await screen.findByTestId("settings-form")
    expect(
      screen.queryByRole("switch", { name: m.settings.autoAnswer })
    ).toBeNull()
    first.unmount()

    renderDialog(listItem({ autoAnswerPermissions: true }))
    const toggle = await screen.findByRole("switch", {
      name: m.settings.autoAnswer,
    })
    expect(toggle).toBeChecked()
    expect(screen.getByText(m.settings.autoAnswerHint)).toBeInTheDocument()
  })

  it("turns automatic permission answers off", async () => {
    backend.answerOnce("extensions_set_auto_answer_permissions", null)
    backend.failOnce(
      "extensions_set_auto_answer_permissions",
      appCommandError("not_found", "no such extension")
    )
    renderDialog(listItem({ autoAnswerPermissions: true }))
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
})
