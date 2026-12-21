import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import type { ReactNode } from "react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

// jsdom has no layout for Motion to drag in; the rows only need to render.
vi.mock("motion/react", () => {
  const MOTION_ONLY = new Set([
    "as",
    "axis",
    "values",
    "onReorder",
    "value",
    "drag",
    "dragListener",
    "dragControls",
    "dragMomentum",
    "layout",
    "onDragStart",
    "onDragEnd",
  ])
  const domProps = (props: Record<string, unknown>) =>
    Object.fromEntries(
      Object.entries(props).filter(([key]) => !MOTION_ONLY.has(key))
    )
  return {
    Reorder: {
      Group: (props: Record<string, unknown> & { children?: ReactNode }) => (
        <ul {...domProps(props)}>{props.children}</ul>
      ),
      Item: (props: Record<string, unknown> & { children?: ReactNode }) => (
        <li {...domProps(props)}>{props.children}</li>
      ),
    },
    useDragControls: () => ({ start: () => {} }),
  }
})

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  quickMessagesList: vi.fn(),
  quickMessagesCreate: vi.fn(),
  quickMessagesUpdate: vi.fn(),
  quickMessagesDelete: vi.fn(),
  quickMessagesReorder: vi.fn(),
}))

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

import enMessages from "@/i18n/messages/en.json"
import { quickMessagesDelete, quickMessagesList } from "@/lib/api"
import type { QuickMessage } from "@/lib/types"

import {
  QuickMessagesSettings,
  type QuickMessagesSettingsProps,
} from "./quick-messages-settings"

function msg(id: number, title: string, content = ""): QuickMessage {
  return {
    id,
    title,
    content,
    sort_order: id,
    created_at: "",
    updated_at: "",
  }
}

function renderPage(props: QuickMessagesSettingsProps = {}) {
  const ui = (p: QuickMessagesSettingsProps) => (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <QuickMessagesSettings {...p} />
    </NextIntlClientProvider>
  )
  const view = render(ui(props))
  return {
    rerender: (next: QuickMessagesSettingsProps) => view.rerender(ui(next)),
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(quickMessagesList).mockResolvedValue([
    msg(1, "Alpha", "first"),
    msg(2, "Beta", "second"),
  ])
  vi.mocked(quickMessagesDelete).mockResolvedValue(undefined)
})

describe("QuickMessagesSettings", () => {
  it("opens the first message by itself when it keeps its own selection", async () => {
    renderPage()
    expect(await screen.findByLabelText("Title")).toHaveValue("Alpha")
    expect(screen.getByLabelText("Content")).toHaveValue("first")
  })

  it("shows only the message its owner selects, and reports picks", async () => {
    const onSelect = vi.fn()
    const { rerender } = renderPage({ selectedId: null, onSelect })

    expect(
      await screen.findByText("Select a quick message to edit.")
    ).toBeInTheDocument()
    expect(screen.queryByLabelText("Title")).toBeNull()

    fireEvent.click(screen.getByText("Beta"))
    expect(onSelect).toHaveBeenCalledWith(2)
    // The owner has not moved yet: nothing opens on its own.
    expect(screen.queryByLabelText("Title")).toBeNull()

    rerender({ selectedId: 2, onSelect })
    expect(screen.getByLabelText("Title")).toHaveValue("Beta")
  })

  it("leaves a deleted selection for its owner to drop", async () => {
    const onSelect = vi.fn()
    renderPage({ selectedId: 1, onSelect })
    expect(await screen.findByLabelText("Title")).toHaveValue("Alpha")

    fireEvent.click(screen.getByRole("button", { name: "Delete" }))
    fireEvent.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", {
        name: "Delete",
      })
    )

    await waitFor(() => expect(quickMessagesDelete).toHaveBeenCalledWith(1))
    await waitFor(() =>
      expect(
        screen.getByText("Select a quick message to edit.")
      ).toBeInTheDocument()
    )
    // Not a neighbour picked in its place.
    expect(onSelect).not.toHaveBeenCalled()
  })

  it("draws the layout it is given from the page's parts", async () => {
    renderPage({
      selectedId: 2,
      renderLayout: (parts) =>
        parts.loading ? null : (
          <div data-testid="layout">
            {parts.messages.map((m) => m.title).join(",")}
            {parts.editor}
          </div>
        ),
    })
    expect(await screen.findByTestId("layout")).toHaveTextContent("Alpha,Beta")
    expect(screen.getByLabelText("Title")).toHaveValue("Beta")
  })
})
