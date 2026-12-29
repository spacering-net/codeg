import { act, cleanup, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { gitAbortOperation } from "@/lib/api"
import type { GitConflictInfo } from "@/lib/types"

/** Each subscription, held until the test lets it in. */
const subs = vi.hoisted(() => ({
  list: [] as {
    event: string
    handler: (payload: unknown) => void
    unlisten: ReturnType<typeof vi.fn>
    resolve: () => void
  }[],
}))

vi.mock("@/lib/platform", () => ({
  subscribe: (event: string, handler: (payload: unknown) => void) =>
    new Promise<() => void>((resolve) => {
      const unlisten = vi.fn()
      subs.list.push({
        event,
        handler,
        unlisten,
        resolve: () => resolve(unlisten),
      })
    }),
}))

vi.mock("@/lib/api", () => ({
  gitListConflicts: vi.fn(() => Promise.resolve(["a.ts"])),
  gitAbortOperation: vi.fn(),
  gitContinueOperation: vi.fn(),
  openMergeWindow: vi.fn(),
}))

vi.mock("sonner", () => ({ toast: { error: vi.fn(), success: vi.fn() } }))

vi.mock("next-intl", () => ({
  useTranslations: () => (key: string) => key,
}))

import { ConflictDialog } from "./conflict-dialog"

const info: GitConflictInfo = {
  has_conflicts: true,
  conflicted_files: ["a.ts"],
  operation: "merge",
}

function dialog(
  conflictInfo: GitConflictInfo | null,
  onResolved = vi.fn(),
  onClose = vi.fn()
) {
  return (
    <ConflictDialog
      conflictInfo={conflictInfo}
      folderId={7}
      folderPath="/repo"
      onClose={onClose}
      onResolved={onResolved}
    />
  )
}

describe("ConflictDialog's merge events", () => {
  beforeEach(() => {
    subs.list = []
  })
  afterEach(() => cleanup())

  it("lets go of a listener that comes in after the dialog closed", async () => {
    const { rerender } = render(dialog(info))
    expect(subs.list).toHaveLength(3)
    rerender(dialog(null))
    await act(async () => {
      for (const s of subs.list) s.resolve()
    })
    for (const s of subs.list) expect(s.unlisten).toHaveBeenCalledTimes(1)
  })

  it("listens once while open, and tells the latest callbacks", async () => {
    const { rerender } = render(dialog(info))
    const onResolved = vi.fn()
    const onClose = vi.fn()
    // A parent drawing again passes new callbacks each time.
    rerender(dialog(info, vi.fn(), vi.fn()))
    rerender(dialog(info, onResolved, onClose))
    expect(subs.list).toHaveLength(3)
    await act(async () => {
      for (const s of subs.list) s.resolve()
    })
    const completed = subs.list.find(
      (s) => s.event === "folder://merge-completed"
    )
    act(() => completed?.handler({ folder_id: 7 }))
    expect(onResolved).toHaveBeenCalledTimes(1)
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it("says why a merge could not be stopped", async () => {
    vi.mocked(gitAbortOperation).mockRejectedValue({
      code: "external_command_failed",
      message: "git merge --abort failed",
      detail: "there is no merge to abort",
    })
    render(dialog(info))
    await userEvent.click(screen.getByRole("button", { name: "abort" }))
    await waitFor(() =>
      expect(vi.mocked(toast.error)).toHaveBeenCalledWith(
        "there is no merge to abort"
      )
    )
  })
})
