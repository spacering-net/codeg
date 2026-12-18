import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({ props: null as unknown }))
vi.mock("@/components/tasks/task-settings-dialog", () => ({
  TaskSettingsPage: (props: {
    folderId: number | null
    onClose: () => void
  }) => {
    h.props = props
    return (
      <button type="button" onClick={props.onClose}>
        save
      </button>
    )
  },
}))

import enMessages from "@/i18n/messages/en.json"

import { MobileNavigatorProvider } from "../mobile-navigator"
import { MobileTaskSettingsScreen } from "./mobile-task-settings-screen"

function renderScreen(folderId: number | "global") {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <MobileTaskSettingsScreen view={{ v: "task-settings", folderId }} />
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  window.history.replaceState(
    null,
    "",
    "/mobile?tab=tasks&v=task-settings&folderId=global"
  )
})

describe("MobileTaskSettingsScreen", () => {
  it("edits the address's scope and goes back once done", () => {
    renderScreen("global")
    expect(
      screen.getByRole("heading", { name: enMessages.Tasks.settingsTitle })
    ).toBeTruthy()
    expect((h.props as { folderId: number | null }).folderId).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: "save" }))
    expect(window.location.search).toBe("?tab=tasks")
  })

  it("passes a folder's scope through", () => {
    renderScreen(7)
    expect((h.props as { folderId: number | null }).folderId).toBe(7)
  })
})
