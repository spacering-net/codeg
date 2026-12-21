import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it } from "vitest"

import { WorkbenchRouteProvider } from "@/contexts/workbench-route-context"
import enMessages from "@/i18n/messages/en.json"

import {
  WorkbenchPageTitle,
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
})
