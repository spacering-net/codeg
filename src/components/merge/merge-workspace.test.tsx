import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import type { GitConflictFileVersions } from "@/lib/types"

const mocks = vi.hoisted(() => ({
  gitListConflicts: vi.fn(),
  gitConflictFileVersions: vi.fn(),
  gitResolveConflict: vi.fn(),
  toastError: vi.fn(),
}))

vi.mock("@/lib/api", () => ({
  gitListConflicts: mocks.gitListConflicts,
  gitConflictFileVersions: mocks.gitConflictFileVersions,
  gitResolveConflict: mocks.gitResolveConflict,
  gitAbortOperation: vi.fn(),
  gitContinueOperation: vi.fn(),
  gitStartPullMerge: vi.fn(),
}))
vi.mock("@/lib/pet/api", () => ({ petCelebrate: vi.fn() }))
vi.mock("@tauri-apps/api/event", () => ({ emit: vi.fn() }))
vi.mock("sonner", () => ({
  toast: { error: mocks.toastError, success: vi.fn(), warning: vi.fn() },
}))
// The editor reports its result text; "accept" settles the last conflict.
vi.mock("./three-pane-merge-editor", () => ({
  ThreePaneMergeEditor: (props: {
    ours: string
    onContentChange: (content: string) => void
    onConflictStatusChange: (hasUnresolved: boolean) => void
  }) => (
    <button
      type="button"
      onClick={() => {
        props.onContentChange(props.ours)
        props.onConflictStatusChange(false)
      }}
    >
      accept {props.ours}
    </button>
  ),
}))

import { MergeWorkspace } from "./merge-workspace"

const REFUSED = "Only UTF-8 files can be merged here: gbk.txt."

function versionsOf(file: string): GitConflictFileVersions {
  return { base: "", ours: `${file} text`, theirs: "", merged: "" }
}

async function renderWorkspace(files: string[]) {
  mocks.gitListConflicts.mockResolvedValue(files)
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MergeWorkspace
        folderId={1}
        folderPath="/repo"
        operation="merge"
        onCompleted={vi.fn()}
        onAborted={vi.fn()}
      />
    </NextIntlClientProvider>
  )
  await flush()
}

const flush = (ms = 0) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })

const markResolved = () => screen.getByRole("button", { name: "Mark Resolved" })

describe("MergeWorkspace", () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.clearAllMocks()
    mocks.gitResolveConflict.mockResolvedValue(undefined)
    mocks.gitConflictFileVersions.mockImplementation(
      async (_path: string, file: string) => {
        if (file === "gbk.txt") {
          throw { code: "invalid_input", message: REFUSED }
        }
        return versionsOf(file)
      }
    )
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it("does not write the previous file's text into one it could not open", async () => {
    await renderWorkspace(["a.txt", "gbk.txt"])
    fireEvent.click(screen.getByText("accept a.txt text"))
    fireEvent.click(markResolved())
    await flush()

    // gbk.txt was selected next, and refused.
    expect(mocks.toastError).toHaveBeenCalledWith(REFUSED)
    expect(markResolved()).toBeDisabled()
    fireEvent.click(markResolved())
    await flush()
    expect(mocks.gitResolveConflict).toHaveBeenCalledTimes(1)
    expect(mocks.gitResolveConflict).toHaveBeenCalledWith(
      "/repo",
      "a.txt",
      "a.txt text"
    )
  })

  it("ignores versions that arrive after another file was selected", async () => {
    let answer: (v: GitConflictFileVersions) => void = () => {}
    mocks.gitConflictFileVersions.mockImplementationOnce(
      () => new Promise((resolve) => (answer = resolve))
    )
    await renderWorkspace(["a.txt", "gbk.txt"])
    fireEvent.click(screen.getByText("gbk.txt"))
    await flush()
    await act(async () => answer(versionsOf("a.txt")))

    expect(screen.queryByText("accept a.txt text")).toBeNull()
    expect(markResolved()).toBeDisabled()
  })

  it("loads a resolved file again when it is back in conflict", async () => {
    await renderWorkspace(["a.txt"])
    fireEvent.click(screen.getByText("accept a.txt text"))
    fireEvent.click(markResolved())
    await flush()
    expect(mocks.gitResolveConflict).toHaveBeenCalledTimes(1)

    // The next commit of a rebase conflicts in the same file, now not UTF-8.
    mocks.gitConflictFileVersions.mockRejectedValue({
      code: "invalid_input",
      message: REFUSED,
    })
    await flush(3000)
    expect(markResolved()).toBeDisabled()
    fireEvent.click(screen.getByText("a.txt"))
    await flush()
    expect(mocks.toastError).toHaveBeenCalledWith(REFUSED)
    expect(markResolved()).toBeDisabled()
    expect(mocks.gitResolveConflict).toHaveBeenCalledTimes(1)
  })

  it("drops a load still pending when its file is resolved elsewhere", async () => {
    let answer: (v: GitConflictFileVersions) => void = () => {}
    mocks.gitConflictFileVersions.mockImplementationOnce(
      () => new Promise((resolve) => (answer = resolve))
    )
    await renderWorkspace(["a.txt"])
    mocks.gitListConflicts.mockResolvedValue([])
    await flush(3000)
    mocks.gitListConflicts.mockResolvedValue(["a.txt"])
    await flush(3000)
    await act(async () => answer(versionsOf("a.txt")))

    expect(screen.queryByText("accept a.txt text")).toBeNull()
    expect(markResolved()).toBeDisabled()
  })

  it("keeps the open file when the conflicts cannot be listed", async () => {
    await renderWorkspace(["a.txt"])
    mocks.gitListConflicts.mockRejectedValue(new Error("git diff failed"))
    await flush(3000)

    expect(screen.getByText("accept a.txt text")).toBeInTheDocument()
    expect(markResolved()).toBeEnabled()
  })

  it("lets the merge complete once the file is staged elsewhere", async () => {
    await renderWorkspace(["gbk.txt"])
    expect(screen.queryByRole("button", { name: "Complete Merge" })).toBeNull()

    mocks.gitListConflicts.mockResolvedValue([])
    await flush(3000)
    expect(
      screen.getByRole("button", { name: "Complete Merge" })
    ).toBeInTheDocument()
  })
})
