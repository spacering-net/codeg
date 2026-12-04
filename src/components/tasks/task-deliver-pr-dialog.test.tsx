import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import type {
  ForgeRemote,
  ForgeSourceMeta,
  WorkTask,
  WorkTaskFolderSettings,
} from "@/lib/types"

const deliverMock = vi.fn().mockResolvedValue("https://example.test/pull/4")
const settingsMock = vi.fn()
const remoteMock = vi.fn()

const setWritebackMock = vi.fn().mockResolvedValue(undefined)
const uncommittedMock = vi.fn()
const prSettingsMock = vi.fn()
const generateMock = vi.fn()
const generateCancelMock = vi.fn().mockResolvedValue(undefined)
const openSettingsMock = vi.fn().mockResolvedValue(undefined)

vi.mock("@/lib/api", () => ({
  workTaskGet: vi.fn().mockRejectedValue(new Error("not in this test")),
  workTaskDeliverPr: (...args: unknown[]) => deliverMock(...args),
  workTaskSettingsEffective: (...args: unknown[]) => settingsMock(...args),
  folderForgeRemote: (...args: unknown[]) => remoteMock(...args),
  workTaskSetWriteback: (...args: unknown[]) => setWritebackMock(...args),
  workTaskUncommittedFiles: (...args: unknown[]) => uncommittedMock(...args),
  getPrTextSettings: (...args: unknown[]) => prSettingsMock(...args),
  workTaskGeneratePrText: (...args: unknown[]) => generateMock(...args),
  workTaskGeneratePrTextCancel: (...args: unknown[]) =>
    generateCancelMock(...args),
  openSettingsWindow: (...args: unknown[]) => openSettingsMock(...args),
}))

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}))

import {
  rememberForgeRemote,
  resetForgeProviderCacheForTests,
} from "@/lib/forge-provider-cache"
import {
  resetPrTextKeptForTests,
  TaskDeliverPrDialog,
} from "./task-deliver-pr-dialog"

function meta(overrides?: Partial<ForgeSourceMeta>): ForgeSourceMeta {
  return {
    provider: "github",
    server_host: "github.com",
    api_base: "https://api.github.com",
    account_id: "acct",
    owner_repo: "acme/widget",
    number: 4,
    url: "https://github.com/acme/widget/pull/4",
    title: "Fix login",
    head_ref: "feature/login",
    ...overrides,
  }
}

function task(overrides?: Partial<WorkTask>): WorkTask {
  return {
    id: 7,
    folder_id: 1,
    title: "Fix login",
    config: null,
    status: "review",
    failure_reason: null,
    last_error: null,
    run_seq: 1,
    sort_order: 1,
    worktree_folder_id: 9,
    conversation_id: 3,
    connection_id: null,
    base_branch: "main",
    base_sha: "abc",
    work_branch: "task/7",
    cleanup_state: null,
    verdict: null,
    result_summary: null,
    files_changed: 3,
    additions: 10,
    deletions: 2,
    merge_commit: null,
    preflight: null,
    archived_at: null,
    scheduled_at: null,
    source_kind: "forge_pr",
    source_meta: meta(),
    created_at: "2026-08-01T00:00:00Z",
    updated_at: "2026-08-01T00:00:00Z",
    started_at: null,
    settled_at: null,
    finished_at: null,
    ...overrides,
  }
}

function settings(
  overrides?: Partial<WorkTaskFolderSettings>
): WorkTaskFolderSettings {
  return {
    default_agent_type: null,
    mode_id: null,
    config_values: {},
    auto_process: false,
    max_concurrent: 2,
    merge_strategy: "squash",
    auto_merge: false,
    auto_compact_percent: 0,
    delete_worktree_default: true,
    ...overrides,
  }
}

function renderDialog(t: WorkTask = task()) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <TaskDeliverPrDialog open onOpenChange={() => {}} task={t} />
    </NextIntlClientProvider>
  )
}

/** An ordinary task — no forge provenance — in a project on `remote`. */
function localTask(overrides?: Partial<WorkTask>): WorkTask {
  return task({ source_kind: null, source_meta: null, ...overrides })
}

function remote(overrides?: Partial<ForgeRemote>): ForgeRemote {
  return {
    server_host: "github.com",
    owner_repo: "acme/site",
    remote_url: "https://github.com/acme/site.git",
    provider: "github",
    supported: true,
    ...overrides,
  }
}

beforeEach(() => {
  deliverMock.mockClear()
  settingsMock.mockReset()
  remoteMock.mockReset()
  uncommittedMock.mockReset()
  uncommittedMock.mockResolvedValue([])
  prSettingsMock.mockReset()
  prSettingsMock.mockResolvedValue(null)
  generateMock.mockReset()
  generateCancelMock.mockClear()
  openSettingsMock.mockClear()
  resetPrTextKeptForTests()
  resetForgeProviderCacheForTests()
})

describe("TaskDeliverPrDialog — the pull request's description", () => {
  it("sends the description with a delivery that opens a pull request", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(remote())
    renderDialog(localTask())

    const body = await screen.findByRole("textbox", {
      name: "Pull request description",
    })
    await userEvent.type(body, "Adds a cache.")
    // The preview shows what codeg adds after it.
    expect(
      screen.getByText(/Adds a cache\.\s+---\s+Prepared by \[codeg\]/)
    ).toBeInTheDocument()
    const cleanup = await screen.findByRole("checkbox", {
      name: /Delete the worktree after delivering/,
    })
    await waitFor(() => expect(cleanup).toBeChecked())
    await userEvent.click(screen.getByRole("button", { name: "Push and open" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(
        7,
        "Fix login",
        false,
        true,
        true,
        undefined,
        undefined,
        undefined,
        "Adds a cache."
      )
    )
  })

  it("fills the title and description with what the agent wrote", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(remote())
    uncommittedMock.mockResolvedValue([{ file: "a.ts", status: "M" }])
    generateMock.mockResolvedValue({
      title: "feat: cache the index",
      body: "## Summary\n\nCaches it.",
      agent_type: "codex",
      notes: ["diffTrimmed"],
    })
    renderDialog(localTask())

    await screen.findByText(/1 file is still uncommitted/)
    await screen.findByText(
      "Pushes this task's branch to acme/site and opens a pull request against main."
    )
    await userEvent.click(
      screen.getByRole("button", {
        name: "Generate the pull request title and description",
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole("textbox", { name: "Pull request title" })
      ).toHaveValue("feat: cache the index")
    )
    expect(
      screen.getByRole("textbox", { name: "Pull request description" })
    ).toHaveValue("## Summary\n\nCaches it.")
    expect(generateMock).toHaveBeenCalledWith(
      expect.objectContaining({
        taskId: 7,
        expectRunSeq: 1,
        closes: null,
        includeUncommitted: true,
        draft: false,
        titleHint: "Fix login",
        bodyHint: null,
      })
    )
    expect(
      screen.getByText(/the diff was shortened to fit/)
    ).toBeInTheDocument()
  })

  it("asks before a generation replaces what the user wrote", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(remote())
    generateMock.mockResolvedValue({
      title: "Generated",
      body: "Generated body",
      agent_type: "codex",
      notes: [],
    })
    renderDialog(localTask())

    const body = await screen.findByRole("textbox", {
      name: "Pull request description",
    })
    await userEvent.type(body, "Mine")
    await screen.findByText(
      "Pushes this task's branch to acme/site and opens a pull request against main."
    )
    await userEvent.click(
      screen.getByRole("button", {
        name: "Generate the pull request title and description",
      })
    )
    expect(generateMock).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole("button", { name: "Replace" }))
    await waitFor(() => expect(body).toHaveValue("Generated body"))
  })

  it("writes one as it opens when the settings say so", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(remote())
    prSettingsMock.mockImplementation((folderId: number | null) =>
      Promise.resolve(
        folderId === null
          ? {
              agent: null,
              instructions: "",
              include_issue_comments: true,
              auto_generate: true,
            }
          : null
      )
    )
    generateMock.mockResolvedValue({
      title: "Auto",
      body: "Auto body",
      agent_type: "codex",
      notes: [],
    })
    renderDialog(localTask())

    await waitFor(() => expect(generateMock).toHaveBeenCalledTimes(1))
    expect(
      await screen.findByRole("textbox", { name: "Pull request description" })
    ).toHaveValue("Auto body")
  })

  it("offers no description for a push into an existing pull request", async () => {
    settingsMock.mockResolvedValue(settings())
    renderDialog()
    await screen.findByRole("button", { name: "Push" })
    expect(screen.queryByRole("textbox", { name: /description/ })).toBeNull()
    expect(prSettingsMock).not.toHaveBeenCalled()
  })
})

describe("TaskDeliverPrDialog", () => {
  it("takes the worktree with the push-back when the folder default says so", async () => {
    settingsMock.mockResolvedValue(settings())
    renderDialog()

    const box = await screen.findByRole("checkbox", {
      name: /Delete the worktree after pushing/,
    })
    await waitFor(() => expect(box).toBeChecked())
    // A push-back names nothing: whether it finishes the task, the cleanup
    // box and whether the thread hears about it are its only controls.
    expect(screen.getAllByRole("checkbox")).toHaveLength(3)
    expect(
      screen.getByRole("checkbox", { name: /Comment in the item's thread/ })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("checkbox", {
        name: "Mark the task as done after pushing",
      })
    ).toBeChecked()

    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, true, true)
    )
    // The thread's answer goes first, bound to the run on screen.
    expect(setWritebackMock).toHaveBeenCalledWith(7, 1, false, {})
  })

  it("keeps the worktree when the box is unchecked", async () => {
    settingsMock.mockResolvedValue(settings())
    renderDialog()

    const box = await screen.findByRole("checkbox", {
      name: /Delete the worktree after pushing/,
    })
    await waitFor(() => expect(box).toBeChecked())
    await userEvent.click(box)

    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, false, true)
    )
  })

  it("starts unchecked when the folder default says keep", async () => {
    settingsMock.mockResolvedValue(settings({ delete_worktree_default: false }))
    renderDialog()

    await waitFor(() => expect(settingsMock).toHaveBeenCalledWith(1))
    expect(
      screen.getByRole("checkbox", {
        name: /Delete the worktree after pushing/,
      })
    ).not.toBeChecked()

    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, false, true)
    )
  })

  it("offers the same choice on the issue shape, alongside title and draft", async () => {
    settingsMock.mockResolvedValue(settings())
    renderDialog(
      task({
        source_kind: "forge_issue",
        source_meta: meta({ head_ref: null }),
      })
    )

    const box = await screen.findByRole("checkbox", {
      name: /Delete the worktree after delivering/,
    })
    await waitFor(() => expect(box).toBeChecked())
    expect(
      screen.getByRole("checkbox", { name: /Open as a draft/ })
    ).toBeInTheDocument()

    await userEvent.click(screen.getByRole("button", { name: "Push and open" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(
        7,
        "Fix login",
        false,
        true,
        true
      )
    )
  })

  /** A task made from several issues picks, at its first delivery, which of
   *  them the pull request closes — every one ticked to begin with — and the
   *  pick travels with the request. */
  it("asks a task of several issues which of them the pull request closes", async () => {
    settingsMock.mockResolvedValue(settings())
    const items = [3, 5, 9].map((number) => ({
      number,
      url: `https://github.com/acme/widget/issues/${number}`,
      title: `issue ${number}`,
    }))
    renderDialog(
      task({
        source_kind: "forge_issue",
        source_meta: meta({ head_ref: null, number: 3, items }),
      })
    )
    expect(
      await screen.findByText(/Merging it closes the issues ticked below/)
    ).toBeInTheDocument()
    const five = screen.getByRole("checkbox", { name: /#5/ })
    expect(five).toBeChecked()
    expect(screen.getByRole("checkbox", { name: /#3/ })).toBeChecked()
    await userEvent.click(five)
    expect(five).not.toBeChecked()

    await userEvent.click(screen.getByRole("button", { name: "Push and open" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(
        7,
        "Fix login",
        false,
        true,
        true,
        [3, 9]
      )
    )
  })

  /** Once fixed, the list only shows: the backend holds every later pull
   *  request of the task to it, so the dialog sends none. */
  it("shows a fixed closing list without letting it change", async () => {
    settingsMock.mockResolvedValue(settings())
    const items = [3, 5].map((number) => ({
      number,
      url: `https://github.com/acme/widget/issues/${number}`,
      title: `issue ${number}`,
    }))
    renderDialog(
      task({
        source_kind: "forge_issue",
        source_meta: meta({ head_ref: null, number: 3, items, pr_closes: [5] }),
      })
    )
    const three = await screen.findByRole("checkbox", { name: /#3/ })
    expect(three).not.toBeChecked()
    expect(three).toBeDisabled()
    expect(screen.getByRole("checkbox", { name: /#5/ })).toBeChecked()
    expect(
      screen.getByText(/edit the pull request's description on the forge/)
    ).toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Push and open" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(
        7,
        "Fix login",
        false,
        true,
        true
      )
    )
  })

  it("offers no worktree choice when there is no worktree left", async () => {
    settingsMock.mockResolvedValue(settings())
    renderDialog(task({ worktree_missing: true }))

    await waitFor(() => expect(settingsMock).toHaveBeenCalled())
    expect(
      screen.queryByRole("checkbox", { name: /Delete the worktree/ })
    ).toBeNull()
    // Whether the push finishes the task (and whether its thread hears about
    // it) is still the user's to say.
    expect(screen.getAllByRole("checkbox")).toHaveLength(2)

    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, false, true)
    )
  })

  // The seed is one await away, and the box is the only control here that
  // destroys something — so a default arriving inside that window must not
  // land on top of an answer the user already gave.
  it("does not let the folder default overwrite a choice made while it loads", async () => {
    let resolveSettings: (s: WorkTaskFolderSettings) => void = () => {}
    settingsMock.mockReturnValue(
      new Promise<WorkTaskFolderSettings>((r) => {
        resolveSettings = r
      })
    )
    renderDialog()

    // Answered before the folder's "delete" default arrives.
    const box = screen.getByRole("checkbox", {
      name: /Delete the worktree after pushing/,
    })
    expect(box).not.toBeChecked()
    await userEvent.click(box)
    expect(box).toBeChecked()
    await userEvent.click(box)

    resolveSettings(settings({ delete_worktree_default: true }))
    await waitFor(() => expect(settingsMock).toHaveBeenCalled())
    expect(box).not.toBeChecked()

    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, false, true)
    )
  })

  it("does not carry the previous task's resolved value into the next open", async () => {
    settingsMock.mockResolvedValue(settings({ delete_worktree_default: true }))
    const { rerender } = render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <TaskDeliverPrDialog open onOpenChange={() => {}} task={task()} />
      </NextIntlClientProvider>
    )
    await waitFor(() =>
      expect(
        screen.getByRole("checkbox", {
          name: /Delete the worktree after pushing/,
        })
      ).toBeChecked()
    )

    // A second task, in a folder whose default never resolves. The box must
    // read "keep" rather than inheriting the first task's answer.
    settingsMock.mockReturnValue(new Promise<WorkTaskFolderSettings>(() => {}))
    rerender(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <TaskDeliverPrDialog
          open
          onOpenChange={() => {}}
          task={task({ id: 8, folder_id: 2 })}
        />
      </NextIntlClientProvider>
    )
    await waitFor(() => expect(settingsMock).toHaveBeenCalledWith(2))
    expect(
      screen.getByRole("checkbox", {
        name: /Delete the worktree after pushing/,
      })
    ).not.toBeChecked()

    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(8, null, false, false, true)
    )
  })

  // The worktree goes only with a delivery that finishes the task: one kept
  // in review runs its next round in it. The box says so by following the
  // one above it, and remembers its answer for when that is ticked again.
  it("takes the worktree only with a delivery that finishes the task", async () => {
    settingsMock.mockResolvedValue(settings())
    renderDialog(
      task({
        source_kind: "forge_issue",
        source_meta: meta({ head_ref: null }),
      })
    )
    const cleanup = await screen.findByRole("checkbox", {
      name: /Delete the worktree after delivering/,
    })
    await waitFor(() => expect(cleanup).toBeChecked())
    const done = screen.getByRole("checkbox", {
      name: "Mark the task as done after delivering",
    })
    expect(done).toBeChecked()
    expect(screen.queryByText(/The task stays in review/)).toBeNull()

    await userEvent.click(done)
    expect(done).not.toBeChecked()
    expect(cleanup).toBeDisabled()
    expect(cleanup).not.toBeChecked()
    expect(screen.getByText(/The task stays in review/)).toBeInTheDocument()

    // Ticked again: the worktree answer given before comes back.
    await userEvent.click(done)
    expect(cleanup).toBeEnabled()
    expect(cleanup).toBeChecked()

    await userEvent.click(done)
    await userEvent.click(screen.getByRole("button", { name: "Push and open" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(
        7,
        "Fix login",
        false,
        false,
        false
      )
    )
  })

  it("keeps a pushed-back task in review on request", async () => {
    settingsMock.mockResolvedValue(settings({ delete_worktree_default: false }))
    renderDialog()
    await waitFor(() => expect(settingsMock).toHaveBeenCalled())

    await userEvent.click(
      screen.getByRole("checkbox", {
        name: "Mark the task as done after pushing",
      })
    )
    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, false, false)
    )
  })

  // An ordinary task goes to its project's `origin`: no issue to link or
  // close, so the description says only where the branch goes.
  it("opens a pull request for an ordinary task on its project's origin", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(remote())
    renderDialog(localTask())

    expect(
      await screen.findByText(
        "Pushes this task's branch to acme/site and opens a pull request against main."
      )
    ).toBeInTheDocument()
    expect(screen.queryByText(/issue/i)).toBeNull()
    expect(
      screen.getByRole("heading", { name: "Deliver as a pull request" })
    ).toBeInTheDocument()
    const cleanup = await screen.findByRole("checkbox", {
      name: /Delete the worktree after delivering/,
    })
    await waitFor(() => expect(cleanup).toBeChecked())

    await userEvent.click(screen.getByRole("checkbox", { name: /draft/ }))
    await userEvent.click(screen.getByRole("button", { name: "Push and open" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, "Fix login", true, true, true)
    )
  })

  // The backend resolves a first local delivery's target from the project's
  // `origin` when it runs, so the dialog reads that remote fresh — never from
  // the board's memory — names what it read, and sends nothing before.
  it("reads the project's remote fresh and shows no form until it has", async () => {
    settingsMock.mockResolvedValue(settings())
    // What the board remembered: a repository the origin no longer names.
    rememberForgeRemote(1, remote({ owner_repo: "old/place" }))
    let resolve: (r: ForgeRemote) => void = () => {}
    remoteMock.mockReturnValue(
      new Promise<ForgeRemote>((r) => {
        resolve = r
      })
    )
    renderDialog(localTask())

    expect(
      screen.getByText("Reading the project's remote…")
    ).toBeInTheDocument()
    expect(screen.queryByText(/old\/place/)).toBeNull()
    expect(screen.queryByRole("button", { name: "Push and open" })).toBeNull()
    expect(
      screen.queryByRole("textbox", { name: "Pull request title" })
    ).toBeNull()

    resolve(remote())
    expect(
      await screen.findByText(
        "Pushes this task's branch to acme/site and opens a pull request against main."
      )
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Push and open" })).toBeEnabled()
    expect(remoteMock).toHaveBeenCalledWith(1)
  })

  it("shows only what is wrong and the way out where the check fails", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(
      remote({
        server_host: "git.corp.example",
        supported: false,
      })
    )
    const first = renderDialog(localTask())
    expect(
      await screen.findByText(/origin is on git\.corp\.example, which codeg/)
    ).toBeInTheDocument()
    expect(
      screen.getByText(/If git\.corp\.example is a self-hosted/)
    ).toBeInTheDocument()
    // No form, no text settings, nothing to send.
    expect(screen.queryByRole("button", { name: "Push and open" })).toBeNull()
    expect(
      screen.queryByRole("textbox", { name: "Pull request title" })
    ).toBeNull()
    expect(
      screen.queryByRole("button", {
        name: "Generate the pull request title and description",
      })
    ).toBeNull()
    expect(screen.queryByRole("checkbox")).toBeNull()
    // The footer's close beside the dialog's own ✕.
    expect(screen.getAllByRole("button", { name: "Close" })).toHaveLength(2)
    // A self-hosted host is recognised once it has an account.
    await userEvent.click(
      screen.getByRole("button", { name: "Open Version Control settings" })
    )
    expect(openSettingsMock).toHaveBeenCalledWith("version-control")
    first.unmount()

    // No origin at all: the commands that add one, no settings to open.
    remoteMock.mockResolvedValue(null)
    const second = renderDialog(localTask())
    expect(
      await screen.findByText(/has no origin remote yet/)
    ).toBeInTheDocument()
    expect(
      screen.getByText("git remote add origin <repository-url>")
    ).toBeInTheDocument()
    expect(
      screen.getByText("git remote set-url origin <repository-url>")
    ).toBeInTheDocument()
    expect(
      screen.getByRole("button", {
        name: "Copy “git remote add origin <repository-url>”",
      })
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("button", {
        name: "Open Version Control settings",
      })
    ).toBeNull()
    expect(screen.getByRole("button", { name: "Check again" })).toBeEnabled()
    second.unmount()

    remoteMock.mockRejectedValue(new Error("offline"))
    renderDialog(localTask())
    expect(
      await screen.findByText(/Could not read this project's remote/)
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Push and open" })).toBeNull()
    expect(deliverMock).not.toHaveBeenCalled()
  })

  it("keeps the problem on screen while it checks again, then shows the form", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(null)
    renderDialog(localTask())
    await screen.findByText(/has no origin remote yet/)
    expect(remoteMock).toHaveBeenCalledTimes(1)

    // The origin was added meanwhile.
    let resolve: (r: ForgeRemote) => void = () => {}
    remoteMock.mockReturnValue(
      new Promise<ForgeRemote>((r) => {
        resolve = r
      })
    )
    await userEvent.click(screen.getByRole("button", { name: "Check again" }))
    expect(screen.getByText(/has no origin remote yet/)).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Checking…" })).toBeDisabled()

    resolve(remote())
    expect(
      await screen.findByText(
        "Pushes this task's branch to acme/site and opens a pull request against main."
      )
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Push and open" })).toBeEnabled()
    expect(screen.queryByRole("button", { name: "Check again" })).toBeNull()
    expect(remoteMock).toHaveBeenCalledTimes(2)
    // Settled on a forge: coming back to the window asks nothing more.
    window.dispatchEvent(new Event("focus"))
    expect(remoteMock).toHaveBeenCalledTimes(2)
  })

  it("checks again on its own when the user comes back to the window", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(remote({ supported: false }))
    renderDialog(localTask())
    await screen.findByText(/origin is on github\.com, which codeg/)

    // An account for the host was added in the settings window.
    remoteMock.mockResolvedValue(remote())
    window.dispatchEvent(new Event("focus"))
    expect(
      await screen.findByText(
        "Pushes this task's branch to acme/site and opens a pull request against main."
      )
    ).toBeInTheDocument()
    expect(remoteMock).toHaveBeenCalledTimes(2)
  })

  it("speaks GitLab's language for a project on GitLab", async () => {
    settingsMock.mockResolvedValue(settings())
    remoteMock.mockResolvedValue(remote({ provider: "gitlab" }))
    renderDialog(localTask())

    expect(
      await screen.findByRole("heading", { name: "Deliver as a merge request" })
    ).toBeInTheDocument()
    expect(screen.getByText("Merge request title")).toBeInTheDocument()
  })

  // Delivered once and kept in review: the next delivery pushes into the
  // pull request it opened — nothing to name, and its record (not the
  // folder's remote) says where.
  it("pushes into the pull request an earlier delivery opened", async () => {
    settingsMock.mockResolvedValue(settings())
    renderDialog(
      localTask({
        delivery: {
          provider: "github",
          server_host: "github.com",
          account_id: "acct",
          owner_repo: "acme/site",
          pr_url: "https://github.com/acme/site/pull/9",
          pr_number: 9,
        },
      })
    )

    expect(
      screen.getByRole("heading", { name: "Update the pull request" })
    ).toBeInTheDocument()
    expect(
      screen.getByText(
        "Pushes the latest commits on task/7 to acme/site, updating the pull request this task opened."
      )
    ).toBeInTheDocument()
    expect(screen.queryByRole("textbox")).toBeNull()
    expect(screen.queryByRole("checkbox", { name: /draft/ })).toBeNull()
    expect(remoteMock).not.toHaveBeenCalled()
    const cleanup = await screen.findByRole("checkbox", {
      name: /Delete the worktree after delivering/,
    })
    await waitFor(() => expect(cleanup).toBeChecked())

    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, true, true)
    )
  })

  it("does the same for an issue's task kept in review", async () => {
    settingsMock.mockResolvedValue(settings({ delete_worktree_default: false }))
    renderDialog(
      task({
        source_kind: "forge_issue",
        source_meta: meta({
          provider: "gitlab",
          head_ref: null,
          result_pr: "https://gitlab.com/acme/widget/-/merge_requests/3",
          result_pr_number: 3,
        }),
      })
    )
    expect(
      screen.getByRole("heading", { name: "Update the merge request" })
    ).toBeInTheDocument()
    await waitFor(() => expect(settingsMock).toHaveBeenCalled())
    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, false, true)
    )
  })
})

describe("TaskDeliverPrDialog with uncommitted files", () => {
  const leftovers = [
    { file: "src/login.ts", status: "M" },
    { file: "notes/new.md", status: "A" },
  ]

  it("commits what the agent left uncommitted, titled after the task by default", async () => {
    settingsMock.mockResolvedValue(settings())
    uncommittedMock.mockResolvedValue(leftovers)
    renderDialog(
      task({
        source_kind: "forge_issue",
        source_meta: meta({ head_ref: null }),
      })
    )

    expect(
      await screen.findByText(/2 files are still uncommitted/)
    ).toBeInTheDocument()
    expect(uncommittedMock).toHaveBeenCalledWith(7)
    expect(screen.getByText("src/login.ts")).toBeInTheDocument()
    expect(screen.getByRole("textbox", { name: "Commit message" })).toHaveValue(
      "Fix login"
    )
    const box = screen.getByRole("checkbox", {
      name: /Delete the worktree after delivering/,
    })
    await waitFor(() => expect(box).toBeChecked())

    await userEvent.click(
      screen.getByRole("button", { name: "Commit, push and open" })
    )
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(
        7,
        "Fix login",
        false,
        true,
        true,
        undefined,
        "Fix login"
      )
    )
  })

  it("will not commit without a message", async () => {
    settingsMock.mockResolvedValue(settings())
    uncommittedMock.mockResolvedValue(leftovers.slice(0, 1))
    renderDialog()

    expect(
      await screen.findByText(/1 file is still uncommitted/)
    ).toBeInTheDocument()
    const message = screen.getByRole("textbox", { name: "Commit message" })
    await userEvent.clear(message)
    const submit = screen.getByRole("button", { name: "Commit and push" })
    expect(submit).toBeDisabled()

    await userEvent.type(message, "  wip  ")
    expect(submit).toBeEnabled()
    await userEvent.click(submit)
    await waitFor(() => expect(deliverMock).toHaveBeenCalledTimes(1))
    expect(deliverMock.mock.calls[0].slice(5)).toEqual([undefined, "wip"])
  })

  it("sends the closing list along with the message", async () => {
    settingsMock.mockResolvedValue(settings())
    uncommittedMock.mockResolvedValue(leftovers)
    const items = [3, 5].map((number) => ({
      number,
      url: `https://github.com/acme/widget/issues/${number}`,
      title: `issue ${number}`,
    }))
    renderDialog(
      task({
        source_kind: "forge_issue",
        source_meta: meta({ head_ref: null, number: 3, items }),
      })
    )
    await screen.findByText(/2 files are still uncommitted/)

    await userEvent.click(
      screen.getByRole("button", { name: "Commit, push and open" })
    )
    await waitFor(() => expect(deliverMock).toHaveBeenCalledTimes(1))
    expect(deliverMock.mock.calls[0].slice(5)).toEqual([[3, 5], "Fix login"])
  })

  it("sends no message when the worktree could not be read", async () => {
    settingsMock.mockResolvedValue(settings())
    uncommittedMock.mockRejectedValue(new Error("git status failed"))
    renderDialog()

    await waitFor(() => expect(uncommittedMock).toHaveBeenCalled())
    expect(
      screen.queryByRole("textbox", { name: "Commit message" })
    ).not.toBeInTheDocument()
    await userEvent.click(screen.getByRole("button", { name: "Push" }))
    await waitFor(() =>
      expect(deliverMock).toHaveBeenCalledWith(7, null, false, true, true)
    )
  })
})
