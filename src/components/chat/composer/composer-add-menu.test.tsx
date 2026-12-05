import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

import { ComposerAddMenu } from "./composer-add-menu"

function openMenu(showNativePaperclip: boolean) {
  const attachments = {
    showNativePaperclip,
    handlePickFiles: vi.fn(async () => {}),
    handlePickFolders: vi.fn(async () => {}),
    handleUploadLocalFiles: vi.fn(async () => {}),
    setServerFilePickerOpen: vi.fn(),
    setServerFolderPickerOpen: vi.fn(),
  }
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ComposerAddMenu attachments={attachments} attachOnly />
    </NextIntlClientProvider>
  )
  fireEvent.keyDown(screen.getByRole("button"), { key: "Enter" })
  return attachments
}

const labels = () =>
  screen.getAllByRole("menuitem").map((item) => item.textContent)

describe("ComposerAddMenu attachments", () => {
  it("opens the native folder picker on the local desktop", () => {
    const attachments = openMenu(true)
    expect(labels()).toEqual(["Attach files", "Attach folders"])
    fireEvent.click(screen.getByRole("menuitem", { name: "Attach folders" }))
    expect(attachments.handlePickFolders).toHaveBeenCalledTimes(1)
    expect(attachments.handlePickFiles).not.toHaveBeenCalled()
  })

  it("opens the server's folder browser everywhere else", () => {
    const attachments = openMenu(false)
    expect(labels()).toEqual([
      "Upload local file",
      "Pick server file",
      "Pick server folder",
    ])
    fireEvent.click(
      screen.getByRole("menuitem", { name: "Pick server folder" })
    )
    expect(attachments.setServerFolderPickerOpen).toHaveBeenCalledWith(true)
    expect(attachments.setServerFilePickerOpen).not.toHaveBeenCalled()
  })
})
