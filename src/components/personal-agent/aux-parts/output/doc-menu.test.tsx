/**
 * The output tab's document right-click: the file tree's ways to open and
 * copy, for a document in the assistant's working directory.
 */

import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

const mocks = vi.hoisted(() => ({
  local: true,
  remoteWindow: false,
  fileApi: false,
  openLocalFile: vi.fn<(path: string) => Promise<void>>(async () => {}),
  revealItemInDir: vi.fn<(path: string) => Promise<void>>(async () => {}),
  openInCode: vi.fn<(path: string) => Promise<void>>(async () => {}),
  downloadWorkspaceFile: vi.fn<
    (root: string, path: string, name: string) => Promise<{ status: string }>
  >(async () => ({ status: "started" })),
  copyTextFromMenu: vi.fn<(text: string) => Promise<boolean>>(async () => true),
  copyFilesToClipboard: vi.fn<(paths: string[]) => Promise<void>>(
    async () => {}
  ),
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
}))

vi.mock("@/lib/platform", () => ({
  isLocalDesktop: () => mocks.local,
  isRemoteDesktopWindow: () => mocks.remoteWindow,
  openLocalFile: mocks.openLocalFile,
  revealItemInDir: mocks.revealItemInDir,
}))
vi.mock("@/lib/api", () => ({
  isWorkspaceFileApiAvailable: () => mocks.fileApi,
  openInCode: mocks.openInCode,
  downloadWorkspaceFile: mocks.downloadWorkspaceFile,
  WORKSPACE_DOWNLOAD_CANCELLED: "cancelled",
}))
vi.mock("@/lib/clipboard-files", () => ({
  copyFilesToClipboard: mocks.copyFilesToClipboard,
}))
vi.mock("@/lib/utils", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/utils")>()
  return { ...actual, copyTextFromMenu: mocks.copyTextFromMenu }
})
vi.mock("sonner", () => ({
  toast: { success: mocks.toastSuccess, error: mocks.toastError },
}))

import { DocMenu } from "./doc-menu"

const onOpen = vi.fn()

function draw(workdir: string | null = "/home/me/assistant") {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <DocMenu path="notes/weekly.md" workdir={workdir} onOpen={onOpen}>
        <button type="button" data-testid="doc">
          weekly.md
        </button>
      </DocMenu>
    </NextIntlClientProvider>
  )
}

function items(): string[] {
  return screen.getAllByRole("menuitem").map((el) => el.textContent ?? "")
}

async function sub(name: string) {
  const trigger = screen.getByRole("menuitem", { name })
  await userEvent.click(trigger)
  fireEvent.keyDown(trigger, { key: "ArrowRight" })
  await screen.findAllByRole("menu")
}

beforeEach(() => {
  mocks.local = true
  mocks.remoteWindow = false
  mocks.fileApi = false
  for (const fn of [
    mocks.openLocalFile,
    mocks.revealItemInDir,
    mocks.openInCode,
    mocks.downloadWorkspaceFile,
    mocks.copyTextFromMenu,
    mocks.copyFilesToClipboard,
    mocks.toastSuccess,
    mocks.toastError,
    onOpen,
  ])
    fn.mockClear()
})

afterEach(cleanup)

describe("a document's right-click in the output tab", () => {
  it("opens it here, with its default app, in Finder or VS Code", async () => {
    draw()
    fireEvent.contextMenu(screen.getByTestId("doc"))
    expect(items()).toEqual([
      "Open File",
      "Open with default app",
      "Open in",
      "Copy",
    ])
    await userEvent.click(screen.getByRole("menuitem", { name: "Open File" }))
    expect(onOpen).toHaveBeenCalledTimes(1)

    fireEvent.contextMenu(screen.getByTestId("doc"))
    await userEvent.click(
      screen.getByRole("menuitem", { name: "Open with default app" })
    )
    expect(mocks.openLocalFile).toHaveBeenCalledWith(
      "/home/me/assistant/notes/weekly.md"
    )

    fireEvent.contextMenu(screen.getByTestId("doc"))
    await sub("Open in")
    await userEvent.click(screen.getByRole("menuitem", { name: "VS Code" }))
    expect(mocks.openInCode).toHaveBeenCalledWith(
      "/home/me/assistant/notes/weekly.md"
    )
  })

  it("copies its paths, relative to the working directory, and the file itself", async () => {
    draw()
    fireEvent.contextMenu(screen.getByTestId("doc"))
    await sub("Copy")
    await userEvent.click(
      screen.getByRole("menuitem", { name: "Relative path" })
    )
    expect(mocks.copyTextFromMenu).toHaveBeenCalledWith("notes/weekly.md")

    fireEvent.contextMenu(screen.getByTestId("doc"))
    await sub("Copy")
    await userEvent.click(
      screen.getByRole("menuitem", { name: "Absolute path" })
    )
    expect(mocks.copyTextFromMenu).toHaveBeenLastCalledWith(
      "/home/me/assistant/notes/weekly.md"
    )

    fireEvent.contextMenu(screen.getByTestId("doc"))
    await sub("Copy")
    await userEvent.click(screen.getByRole("menuitem", { name: "File" }))
    expect(mocks.copyFilesToClipboard).toHaveBeenCalledWith([
      "/home/me/assistant/notes/weekly.md",
    ])
  })

  it("downloads it from another machine, where the system's apps cannot reach it", async () => {
    mocks.local = false
    mocks.fileApi = true
    draw()
    fireEvent.contextMenu(screen.getByTestId("doc"))
    expect(items()).toEqual(["Open File", "Open in", "Copy", "Download file"])
    await userEvent.click(
      screen.getByRole("menuitem", { name: "Download file" })
    )
    expect(mocks.downloadWorkspaceFile).toHaveBeenCalledWith(
      "/home/me/assistant",
      "notes/weekly.md",
      "weekly.md"
    )
    // Not the file itself: it would land on the other machine's clipboard.
    fireEvent.contextMenu(screen.getByTestId("doc"))
    await sub("Copy")
    expect(screen.queryByRole("menuitem", { name: "File" })).toBeNull()
  })

  it("only opens it here without a working directory", () => {
    draw(null)
    fireEvent.contextMenu(screen.getByTestId("doc"))
    expect(items()).toEqual(["Open File"])
  })
})
