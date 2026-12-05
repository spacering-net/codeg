/**
 * A file a message on the assistants page links: its right-click is the
 * output tab's document menu, resolved the way a click on the badge is.
 */

import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

const mocks = vi.hoisted(() => ({
  local: true,
  fileApi: false,
  openLinkOrFile: vi.fn<(url: string) => Promise<void>>(async () => {}),
  openLocalFile: vi.fn<(path: string) => Promise<void>>(async () => {}),
  revealItemInDir: vi.fn<(path: string) => Promise<void>>(async () => {}),
  openInCode: vi.fn<(path: string) => Promise<void>>(async () => {}),
  getHomeDirectory: vi.fn<() => Promise<string>>(async () => "/Users/me"),
  downloadWorkspaceFile: vi.fn<
    (root: string, path: string, name: string) => Promise<{ status: string }>
  >(async () => ({ status: "started" })),
  copyTextFromMenu: vi.fn<(text: string) => Promise<boolean>>(async () => true),
  copyFilesToClipboard: vi.fn<(paths: string[]) => Promise<void>>(
    async () => {}
  ),
}))

vi.mock("@/lib/platform", () => ({
  isLocalDesktop: () => mocks.local,
  isRemoteDesktopWindow: () => false,
  openLocalFile: mocks.openLocalFile,
  revealItemInDir: mocks.revealItemInDir,
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  isWorkspaceFileApiAvailable: () => mocks.fileApi,
  openInCode: mocks.openInCode,
  getHomeDirectory: mocks.getHomeDirectory,
  downloadWorkspaceFile: mocks.downloadWorkspaceFile,
}))
vi.mock("@/lib/clipboard-files", () => ({
  copyFilesToClipboard: mocks.copyFilesToClipboard,
}))
vi.mock("@/lib/utils", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/utils")>()),
  copyTextFromMenu: mocks.copyTextFromMenu,
}))
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))
vi.mock("@/contexts/active-folder-context", () => ({
  useActiveFolder: () => ({
    activeFolderId: 1,
    activeFolder: { path: "/repo" },
  }),
}))
// The click's own opener (drawer, built-in browser) is tested where it lives.
vi.mock("@/components/ai-elements/link-safety", async (importOriginal) => ({
  ...(await importOriginal<
    typeof import("@/components/ai-elements/link-safety")
  >()),
  useOpenLinkOrFile: () => mocks.openLinkOrFile,
}))

import { MarkdownImageProvider } from "@/components/ai-elements/markdown-local-image"
import {
  FileReferenceActions,
  FileReferenceMenuContext,
} from "@/components/message/file-reference-actions"
import { resetHomeDirCacheForTests } from "@/lib/file-open-target"

import { renderPaFileMenu } from "./file-menu"

function draw(target: string) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MarkdownImageProvider rootPath="/home/me/assistant">
        <FileReferenceMenuContext.Provider value={renderPaFileMenu}>
          <FileReferenceActions target={target}>
            <button type="button" data-testid="badge">
              a.md
            </button>
          </FileReferenceActions>
        </FileReferenceMenuContext.Provider>
      </MarkdownImageProvider>
    </NextIntlClientProvider>
  )
}

function open() {
  fireEvent.contextMenu(screen.getByTestId("badge"))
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
  mocks.fileApi = false
  resetHomeDirCacheForTests()
  for (const fn of [
    mocks.openLinkOrFile,
    mocks.openLocalFile,
    mocks.revealItemInDir,
    mocks.openInCode,
    mocks.downloadWorkspaceFile,
    mocks.copyTextFromMenu,
    mocks.copyFilesToClipboard,
  ])
    fn.mockClear()
})

afterEach(cleanup)

describe("a linked file's right-click on the assistants page", () => {
  it("is the output tab's menu, its Open File the badge's own click", async () => {
    draw("./notes/a.md#L3")
    open()
    expect(items()).toEqual([
      "Open File",
      "Open with default app",
      "Open in",
      "Copy",
    ])
    await userEvent.click(screen.getByRole("menuitem", { name: "Open File" }))
    expect(mocks.openLinkOrFile).toHaveBeenCalledWith("./notes/a.md#L3")

    // Under the assistant's working directory, not the active folder.
    open()
    await sub("Open in")
    await userEvent.click(screen.getByRole("menuitem", { name: "VS Code" }))
    expect(mocks.openInCode).toHaveBeenCalledWith(
      "/home/me/assistant/notes/a.md"
    )

    open()
    await sub("Copy")
    await userEvent.click(
      screen.getByRole("menuitem", { name: "Relative path" })
    )
    expect(mocks.copyTextFromMenu).toHaveBeenCalledWith("notes/a.md")

    open()
    await sub("Copy")
    await userEvent.click(screen.getByRole("menuitem", { name: "File" }))
    expect(mocks.copyFilesToClipboard).toHaveBeenCalledWith([
      "/home/me/assistant/notes/a.md",
    ])
  })

  it("downloads from the working directory it resolved under", async () => {
    mocks.local = false
    mocks.fileApi = true
    draw("./notes/a.md")
    open()
    await userEvent.click(
      screen.getByRole("menuitem", { name: "Download file" })
    )
    expect(mocks.downloadWorkspaceFile).toHaveBeenCalledWith(
      "/home/me/assistant",
      "notes/a.md",
      "a.md"
    )
  })

  it("disables what has no relative form", async () => {
    mocks.local = false
    mocks.fileApi = true
    draw("/elsewhere/b.md")
    open()
    expect(items()).toEqual(["Open File", "Open in", "Copy", "Download file"])
    expect(
      screen.getByRole("menuitem", { name: "Download file" })
    ).toHaveAttribute("data-disabled")
    await sub("Copy")
    expect(
      screen.getByRole("menuitem", { name: "Relative path" })
    ).toHaveAttribute("data-disabled")
  })

  it("hands the system's apps a ~ path expanded", async () => {
    draw("~/notes/c.md")
    open()
    await userEvent.click(
      await screen.findByRole("menuitem", { name: "Open with default app" })
    )
    expect(mocks.openLocalFile).toHaveBeenCalledWith("/Users/me/notes/c.md")
  })
})
