import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it } from "vitest"

import {
  WorkbenchRouteProvider,
  useWorkbenchRoute,
} from "@/contexts/workbench-route-context"
import enMessages from "@/i18n/messages/en.json"

import {
  WorkbenchPageTitle,
  WorkbenchTitleAsTab,
  WorkbenchTitleBackHidden,
} from "./workbench-page-title"

const back = enMessages.Folder.folderTitleBar.backToConversations

function renderTitle(node: React.ReactNode) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <WorkbenchRouteProvider>{node}</WorkbenchRouteProvider>
    </NextIntlClientProvider>
  )
}

describe("WorkbenchPageTitle", () => {
  it("leads with the way back to the conversations", () => {
    renderTitle(<WorkbenchPageTitle title="Tasks" />)
    expect(screen.getByRole("button", { name: back })).toBeTruthy()
    expect(screen.getByRole("heading", { name: "Tasks" })).toBeTruthy()
  })

  it("has none under a host with its own back", () => {
    renderTitle(
      <WorkbenchTitleBackHidden>
        <WorkbenchPageTitle title="Tasks" />
      </WorkbenchTitleBackHidden>
    )
    expect(screen.queryByRole("button", { name: back })).toBeNull()
    expect(screen.getByRole("heading", { name: "Tasks" })).toBeTruthy()
  })

  it("is a tab seated on the page's island there, its × the way back", () => {
    function Route() {
      return <span data-testid="route">{useWorkbenchRoute().routeId}</span>
    }
    function Enter() {
      const { setRoute } = useWorkbenchRoute()
      return (
        <button type="button" onClick={() => setRoute("tasks")}>
          enter
        </button>
      )
    }
    const { container } = renderTitle(
      <>
        <Enter />
        <Route />
        <WorkbenchTitleAsTab>
          <WorkbenchPageTitle title="Tasks" trail={<span>trail</span>} />
        </WorkbenchTitleAsTab>
      </>
    )
    const tab = container.querySelector("[data-island-tab]")!
    expect(tab).not.toBeNull()
    expect(tab).toContainElement(screen.getByRole("heading", { name: "Tasks" }))
    expect(tab).toContainElement(screen.getByText("trail"))

    fireEvent.click(screen.getByText("enter"))
    expect(screen.getByTestId("route").textContent).toBe("tasks")
    const close = screen.getByRole("button", { name: back })
    expect(tab).toContainElement(close)
    fireEvent.click(close)
    expect(screen.getByTestId("route").textContent).toBe("conversations")
  })

  it("drops the × in a tab under a host with its own back", () => {
    renderTitle(
      <WorkbenchTitleBackHidden>
        <WorkbenchTitleAsTab>
          <WorkbenchPageTitle title="Tasks" />
        </WorkbenchTitleAsTab>
      </WorkbenchTitleBackHidden>
    )
    expect(screen.queryByRole("button", { name: back })).toBeNull()
  })
})
