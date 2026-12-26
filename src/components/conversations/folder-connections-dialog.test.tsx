import {
  act,
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  testKinds,
  testSource,
} from "@/components/agents/source-picker/test-fixtures"
import enMessages from "@/i18n/messages/en.json"
import { getFolder, setFolderSourceLimits } from "@/lib/api"
import { listSources } from "@/lib/api/sources"
import type { FolderDetail } from "@/lib/types"
import { refreshSources, resetSourcesForTest } from "@/stores/sources-store"

import { withLimit } from "./folder-connections"
import { FolderConnectionsDialog } from "./folder-connections-dialog"

vi.mock("sonner", () => ({ toast: { error: vi.fn() } }))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  getFolder: vi.fn(),
  setFolderSourceLimits: vi.fn(),
}))
vi.mock("@/lib/api/sources", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/sources")>()),
  listSources: vi.fn(),
}))
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(() => Promise.resolve(() => {})),
  onTransportReconnect: () => null,
}))

const copy = enMessages.Folder.sidebar.folderConnections
const save = vi.mocked(setFolderSourceLimits)

/** The repository (1), as stored, and a worktree of it (2). */
let repo: FolderDetail
const folder = (id: number, more: Partial<FolderDetail>) =>
  ({
    id,
    name: `folder-${id}`,
    parent_id: null,
    source_limits: {},
    ...more,
  }) as FolderDetail

async function open(folderId = 1) {
  const onClose = vi.fn()
  await act(async () => {
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <FolderConnectionsDialog folderId={folderId} onClose={onClose} />
      </NextIntlClientProvider>
    )
  })
  await act(() => refreshSources())
  return onClose
}

const claude = () => screen.getByRole("group", { name: "Claude Code" })
const mode = () => within(claude()).getByRole("combobox")
const box = (name: string) => within(claude()).getByRole("checkbox", { name })

async function choose(option: string) {
  await userEvent.click(mode())
  await userEvent.click(await screen.findByRole("option", { name: option }))
}

beforeEach(() => {
  resetSourcesForTest()
  repo = folder(1, {})
  vi.mocked(getFolder).mockReset()
  vi.mocked(getFolder).mockImplementation(async (id) =>
    id === 2 ? folder(2, { parent_id: 1 }) : repo
  )
  save.mockReset()
  save.mockImplementation(async (_, kind, ids) => {
    const source_limits = withLimit(repo.source_limits ?? {}, kind, ids)
    repo = { ...repo, source_limits }
    return repo
  })
  vi.mocked(toast.error).mockClear()
  vi.mocked(listSources).mockResolvedValue(
    testKinds(
      testSource("claude_code"),
      testSource("claude_code@work", "Work"),
      testSource("codex")
    )
  )
})
afterEach(cleanup)

describe("FolderConnectionsDialog", () => {
  it("limits an agent to the ones ticked, starting with all of them", async () => {
    await open()
    // Codex has one connection: nothing to choose.
    expect(screen.queryByRole("group", { name: "Codex" })).toBeNull()
    expect(mode()).toHaveTextContent(copy.any)
    expect(within(claude()).queryByRole("checkbox")).toBeNull()

    await choose(copy.ticked)
    expect(save).toHaveBeenLastCalledWith(1, "claude_code", [
      "claude_code",
      "claude_code@work",
    ])
    await userEvent.click(box("Its own settings"))
    expect(save).toHaveBeenLastCalledWith(1, "claude_code", [
      "claude_code@work",
    ])
    // The last one stays: with none ticked there would be no limit.
    expect(box("Work")).toBeChecked()
    expect(box("Work")).toBeDisabled()

    await choose(copy.any)
    expect(save).toHaveBeenLastCalledWith(1, "claude_code", [])
    expect(within(claude()).queryByRole("checkbox")).toBeNull()
  })

  it("shows and sets a worktree's repository", async () => {
    repo = folder(1, { source_limits: { claude_code: ["claude_code@work"] } })
    await open(2)
    expect(box("Work")).toBeChecked()
    await userEvent.click(box("Its own settings"))
    expect(save).toHaveBeenCalledExactlyOnceWith(1, "claude_code", [
      "claude_code",
      "claude_code@work",
    ])
  })

  it("lets go of one that was removed", async () => {
    repo = folder(1, {
      source_limits: { claude_code: ["claude_code@work", "claude_code@gone"] },
    })
    await open()
    expect(within(claude()).getByText("Removed")).toBeInTheDocument()
    await userEvent.click(box("gone"))
    expect(save).toHaveBeenLastCalledWith(1, "claude_code", [
      "claude_code@work",
    ])
    expect(within(claude()).queryByText("Removed")).toBeNull()
  })

  it("goes back to what is stored when a change couldn't be saved", async () => {
    save.mockRejectedValue(new Error("the disk is full"))
    await open()
    await choose(copy.ticked)
    await waitFor(() => expect(mode()).toHaveTextContent(copy.any))
    expect(toast.error).toHaveBeenCalledWith(
      "Couldn't save the folder's connections: the disk is full"
    )
  })

  it("saves one change after the other, and only the newest that waits", async () => {
    vi.mocked(listSources).mockResolvedValue(
      testKinds(
        testSource("claude_code"),
        testSource("claude_code@work", "Work"),
        testSource("claude_code@home", "Home")
      )
    )
    const own = "claude_code"
    const work = "claude_code@work"
    const home = "claude_code@home"
    repo = folder(1, { source_limits: { claude_code: [own, work, home] } })
    const store = save.getMockImplementation()!
    let finishFirst = () => {}
    save.mockImplementationOnce(async (...change) => {
      await new Promise<void>((resolve) => {
        finishFirst = resolve
      })
      return store(...change)
    })
    await open()
    await userEvent.click(box("Its own settings"))
    await userEvent.click(box("Work"))
    await userEvent.click(box("Its own settings"))
    // Shown at once, sent only when the first is stored.
    expect(box("Its own settings")).toBeChecked()
    expect(box("Work")).not.toBeChecked()
    expect(save).toHaveBeenCalledExactlyOnceWith(1, own, [work, home])

    await act(async () => finishFirst())
    await waitFor(() => expect(save).toHaveBeenCalledTimes(2))
    expect(save).toHaveBeenLastCalledWith(1, own, [own, home])
    expect(repo.source_limits).toEqual({ claude_code: [own, home] })
    expect(box("Its own settings")).toBeChecked()
    expect(box("Work")).not.toBeChecked()
  })

  it("shows what is stored when the last of several couldn't be saved", async () => {
    repo = folder(1, {
      source_limits: { claude_code: ["claude_code", "claude_code@work"] },
    })
    await open()
    await userEvent.click(box("Work"))
    await waitFor(() =>
      expect(repo.source_limits).toEqual({ claude_code: ["claude_code"] })
    )
    save.mockRejectedValue(new Error("the disk is full"))
    await userEvent.click(box("Work"))
    await waitFor(() => expect(toast.error).toHaveBeenCalled())
    await waitFor(() => expect(box("Work")).not.toBeChecked())
    expect(box("Its own settings")).toBeChecked()
  })

  it("says why the folder couldn't be read", async () => {
    vi.mocked(getFolder).mockRejectedValue(new Error("not there"))
    await open()
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Couldn't read the connections: not there"
    )
  })
})
