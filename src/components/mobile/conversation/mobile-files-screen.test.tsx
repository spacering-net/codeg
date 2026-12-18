import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useState } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({ activeFolderId: 1, activeFolder: null }),
}))
// The panel itself: its state, and the two things a person does in it.
vi.mock("@/components/layout/aux-panel", async () => {
  const { useAuxPanelContext } = await import("@/contexts/aux-panel-context")
  return {
    AuxPanel: () => {
      const { isOpen, activeTab, setActiveTab, setOpen } = useAuxPanelContext()
      if (!isOpen) return null
      return (
        <div data-testid="panel" data-tab={activeTab}>
          <button type="button" onClick={() => setActiveTab("git_log")}>
            commits
          </button>
          <button type="button" onClick={() => setOpen(false)}>
            close
          </button>
        </div>
      )
    },
  }
})

import enMessages from "@/i18n/messages/en.json"
import {
  AuxPanelProvider,
  useAuxPanelContext,
} from "@/contexts/aux-panel-context"
import { resetAppWorkspaceStore } from "@/stores/app-workspace-store"

import {
  MobileNavigatorProvider,
  useMobileNavigator,
} from "../mobile-navigator"
import { MobileFilesScreen } from "./mobile-files-screen"

function PanelState() {
  const { isOpen, activeTab } = useAuxPanelContext()
  return <output data-testid="state">{`${isOpen}:${activeTab}`}</output>
}

function Screen() {
  const { view } = useMobileNavigator().location
  const [mounted, setMounted] = useState(true)
  return (
    <>
      <PanelState />
      <button type="button" onClick={() => setMounted(false)}>
        leave
      </button>
      {mounted && view?.v === "files" ? (
        <MobileFilesScreen view={view} />
      ) : null}
    </>
  )
}

function renderScreen() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AuxPanelProvider>
        <MobileNavigatorProvider>
          <Screen />
        </MobileNavigatorProvider>
      </AuxPanelProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  resetAppWorkspaceStore()
  localStorage.clear()
  window.history.replaceState(
    null,
    "",
    "/mobile?tab=inbox&v=files&id=4&t=changes"
  )
})

describe("MobileFilesScreen", () => {
  it("holds the panel open on the address's tab, even on a page opened right here", () => {
    renderScreen()
    expect(screen.getByTestId("panel").dataset.tab).toBe("changes")
  })

  it("puts the panel's tab into the address", () => {
    renderScreen()
    fireEvent.click(screen.getByRole("button", { name: "commits" }))
    expect(window.location.search).toBe("?tab=inbox&v=files&id=4&t=git_log")
  })

  it("stays, panel open, when the panel closes itself", () => {
    // A tap on the selected tab, or the file tree handing a file to the
    // viewer above: this screen is the panel, so it stays.
    renderScreen()
    fireEvent.click(screen.getByRole("button", { name: "close" }))
    expect(window.location.search).toBe("?tab=inbox&v=files&id=4&t=changes")
    expect(screen.getByTestId("panel").dataset.tab).toBe("changes")
  })

  it("puts the panel back as it was on the way out", () => {
    renderScreen()
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "leave" }))
    })
    expect(screen.getByTestId("state").textContent).toBe(
      "false:session_details"
    )
  })
})
