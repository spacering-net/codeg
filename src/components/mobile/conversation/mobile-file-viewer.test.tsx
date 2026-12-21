import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  view: { mode: "conversation", activePane: "conversation" },
  activateConversationPane: vi.fn(),
}))

vi.mock("@/contexts/workspace-context", () => ({
  useWorkspaceView: () => h.view,
  useWorkspaceActions: () => ({
    activateConversationPane: h.activateConversationPane,
  }),
  useWorkspaceFileTabs: () => ({ activeFileTab: { title: "main.rs" } }),
}))
vi.mock("@/components/files/file-workspace-header", () => ({
  FileWorkspaceHeader: () => <div data-testid="file-header" />,
}))
vi.mock("@/components/files/file-workspace-panel", () => ({
  FileWorkspacePanel: () => <div data-testid="file-panel" />,
}))

import enMessages from "@/i18n/messages/en.json"

import { MobileFileViewer, useMobileFileViewerOpen } from "./mobile-file-viewer"

/** As the shell uses them. */
function Viewer({
  enabled,
  place = "/mobile?tab=conversations&v=conv&id=5",
}: {
  enabled: boolean
  place?: string
}) {
  return <MobileFileViewer open={useMobileFileViewerOpen(enabled, place)} />
}

const wrapper = ({ children }: { children: ReactNode }) => (
  <NextIntlClientProvider locale="en" messages={enMessages}>
    {children}
  </NextIntlClientProvider>
)

beforeEach(() => {
  h.view = { mode: "conversation", activePane: "conversation" }
  h.activateConversationPane.mockReset()
  window.history.replaceState(null, "", "/mobile?tab=conversations&v=conv&id=5")
})

describe("MobileFileViewer", () => {
  it("is up while the file pane is, over a pushed screen", () => {
    const { rerender } = render(<Viewer enabled />, { wrapper })
    expect(screen.queryByTestId("file-panel")).toBeNull()
    h.view = { mode: "fusion", activePane: "files" }
    rerender(<Viewer enabled />)
    expect(screen.getByTestId("file-panel")).toBeTruthy()
    expect(screen.getByRole("heading", { name: "main.rs" })).toBeTruthy()
    // Not over a tab root.
    rerender(<Viewer enabled={false} />)
    expect(screen.queryByTestId("file-panel")).toBeNull()
  })

  it("goes back to the conversation pane on back, address unchanged", async () => {
    h.view = { mode: "fusion", activePane: "files" }
    render(<Viewer enabled />, { wrapper })
    const before = window.history.length
    expect(before).toBeGreaterThan(0)
    fireEvent.click(
      screen.getByRole("button", { name: enMessages.Mobile.back })
    )
    await act(
      () =>
        new Promise<void>((resolve) =>
          window.addEventListener("popstate", () => resolve(), { once: true })
        )
    )
    expect(h.activateConversationPane).toHaveBeenCalled()
    expect(window.location.search).toBe("?tab=conversations&v=conv&id=5")
  })

  it("goes when another place is shown with it up", () => {
    h.view = { mode: "fusion", activePane: "files" }
    const { rerender } = render(<Viewer enabled />, { wrapper })
    expect(h.activateConversationPane).not.toHaveBeenCalled()
    rerender(<Viewer enabled place="/mobile?tab=assistant&v=bot" />)
    expect(h.activateConversationPane).toHaveBeenCalledTimes(1)
  })
})
