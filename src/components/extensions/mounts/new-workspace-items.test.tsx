import { act, fireEvent, render, screen, within } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import fragment from "@/i18n/extensions/B6.json"
import u3Fragment from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockCall,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  NewWorkspaceDraft,
  NewWorkspaceItemContribution,
  NewWorkspacePatch,
  NewWorkspaceTarget,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ExtensionNewWorkspaceItems,
  NEW_WORKSPACE_DEBOUNCE_MS,
  checkNewWorkspacePatch,
  isAcceptablePath,
  isValidGitRefName,
} from "./new-workspace-items"

const m = fragment.en
const COMMAND = "extensions_contrib_request"

function extension(
  instance: string,
  title: string,
  newWorkspaceItems: NewWorkspaceItemContribution[]
): ExtensionContributions {
  const contributions = {
    instance,
    activation: `${instance}-1`,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [],
    statusBar: [],
    navBadges: [],
    mounts: { newWorkspaceItems },
  }
  return contributions as unknown as ExtensionContributions
}

function field(
  id: string,
  title: string,
  control: NewWorkspaceItemContribution["control"],
  targets?: NewWorkspaceTarget[]
): NewWorkspaceItemContribution {
  return { id, title: { en: title }, control, ...(targets ? { targets } : {}) }
}

function show(list: ExtensionContributions[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function ok(value: unknown) {
  return { kind: "ok", value }
}

function fromExtension(name: string): string {
  return m.fromExtension.replace("{name}", name)
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B6: m, U3: u3Fragment.en } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

function Items({
  target = "worktree",
  draft,
  onApplyPatch = () => {},
}: {
  target?: NewWorkspaceTarget
  draft?: NewWorkspaceDraft
  onApplyPatch?: (patch: NewWorkspacePatch) => void
}) {
  return (
    <Intl>
      <ExtensionNewWorkspaceItems
        target={target}
        draft={draft ?? { target, path: "/work/repo-wt" }}
        onApplyPatch={onApplyPatch}
      />
    </Intl>
  )
}

/** Let the answered promises settle and React render their results. */
async function settle() {
  await act(async () => {
    await Promise.resolve()
    await Promise.resolve()
    await Promise.resolve()
  })
}

async function advance(ms: number) {
  await act(async () => {
    vi.advanceTimersByTime(ms)
  })
}

function input(call: MockCall | undefined) {
  return (call?.args.input ?? null) as {
    draft: NewWorkspaceDraft
    query?: string | null
    value?: unknown
  } | null
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
})

afterEach(() => {
  resetExtensionsStore()
  vi.useRealTimers()
})

describe("ExtensionNewWorkspaceItems", () => {
  it("shows each declared item of the form's target with its control", async () => {
    backend.answer(COMMAND, ok({ options: [] }))
    show([
      extension("acme.templates", "Templates", [
        field("template", "Template", "select"),
        field("deps", "Install dependencies", "toggle", ["workspace"]),
        field("issue", "Issue", "search", ["worktree"]),
      ]),
      extension("acme.other", "Other", [
        field("only-workspace", "Workspace only", "toggle", ["workspace"]),
      ]),
    ])
    render(<Items target="worktree" />)
    await settle()

    const group = screen.getByRole("group", { name: "Templates" })
    expect(within(group).getByText(fromExtension("Templates"))).toBeVisible()
    expect(
      within(group).getByRole("combobox", { name: "Template" })
    ).toBeInTheDocument()
    expect(
      within(group).getByRole("searchbox", { name: "Issue" })
    ).toBeInTheDocument()
    // Declared for the other form only.
    expect(
      screen.queryByRole("switch", { name: "Install dependencies" })
    ).not.toBeInTheDocument()
    expect(screen.queryByRole("group", { name: "Other" })).toBeNull()
    expect(screen.queryByText(fromExtension("Other"))).toBeNull()
  })

  it("asks for options with the draft and drops answers for an older draft", async () => {
    vi.useFakeTimers()
    show([
      extension("acme.templates", "Templates", [
        field("template", "Template", "select"),
      ]),
    ])
    const older = backend.defer(COMMAND)
    backend.answerOnce(
      COMMAND,
      ok({ options: [{ value: { id: "new" }, title: "For the new path" }] })
    )
    const draftA: NewWorkspaceDraft = {
      target: "worktree",
      path: "/work/a",
      branch: "feature/a",
      repositoryPath: "/work/repo",
    }
    const view = render(<Items draft={draftA} />)
    await advance(0)

    expect(backend.callsTo(COMMAND)).toHaveLength(1)
    expect(backend.callsTo(COMMAND)[0].args).toMatchObject({
      instance: "acme.templates",
      kind: "newWorkspaceOptions",
      id: "template",
    })
    expect(input(backend.callsTo(COMMAND)[0])?.draft).toEqual({
      target: "worktree",
      path: "/work/a",
      branch: "feature/a",
      baseRef: null,
      repositoryPath: "/work/repo",
      values: {},
    })

    // The form changes: a new request once the debounce passes.
    view.rerender(<Items draft={{ ...draftA, path: "/work/b" }} />)
    await advance(NEW_WORKSPACE_DEBOUNCE_MS - 1)
    expect(backend.callsTo(COMMAND)).toHaveLength(1)
    await advance(1)
    expect(backend.callsTo(COMMAND)).toHaveLength(2)
    expect(input(backend.callsTo(COMMAND)[1])?.draft.path).toBe("/work/b")
    await settle()

    // The answer for the older draft arrives last: dropped.
    older.resolve(
      ok({ options: [{ value: { id: "old" }, title: "For the old path" }] })
    )
    await settle()

    fireEvent.keyDown(screen.getByRole("combobox", { name: "Template" }), {
      key: "Enter",
    })
    expect(
      screen.getByRole("option", { name: "For the new path" })
    ).toBeInTheDocument()
    expect(screen.queryByText("For the old path")).toBeNull()
  })

  it("applies only the checked part of a patch", async () => {
    backend.answer(COMMAND, (args: Record<string, unknown>) =>
      args.kind === "newWorkspaceApply"
        ? ok({
            patch: {
              path: "/work/repo-issue-42",
              branch: "bad..name",
              baseRef: "origin/main",
              command: "rm -rf /",
            },
          })
        : ok({ options: [] })
    )
    show([
      extension("acme.issues", "Issues", [
        field("deps", "Install dependencies", "toggle"),
      ]),
    ])
    const onApplyPatch = vi.fn()
    render(
      <Items
        draft={{ target: "worktree", path: "/work/wt", branch: "cv-main" }}
        onApplyPatch={onApplyPatch}
      />
    )

    fireEvent.click(
      screen.getByRole("switch", { name: "Install dependencies" })
    )
    await settle()

    const call = backend.lastCall(COMMAND)
    expect(call?.args).toMatchObject({
      instance: "acme.issues",
      kind: "newWorkspaceApply",
      id: "deps",
    })
    expect(input(call)?.value).toBe(true)
    expect(input(call)?.draft).toMatchObject({
      path: "/work/wt",
      branch: "cv-main",
      values: { deps: true },
    })
    expect(onApplyPatch).toHaveBeenCalledTimes(1)
    expect(onApplyPatch).toHaveBeenCalledWith({
      path: "/work/repo-issue-42",
      baseRef: "origin/main",
    })
  })

  it("renders nothing while extensions are off", async () => {
    vi.useFakeTimers()
    backend.answer(COMMAND, ok({ options: [] }))
    show(
      [
        extension("acme.templates", "Templates", [
          field("template", "Template", "select"),
        ]),
      ],
      false
    )
    const { container } = render(<Items target="workspace" />)
    await advance(NEW_WORKSPACE_DEBOUNCE_MS * 2)
    expect(container).toBeEmptyDOMElement()
    expect(backend.calls).toHaveLength(0)
  })

  it("renders nothing when no extension declares an item for the form", async () => {
    vi.useFakeTimers()
    show([
      extension("acme.templates", "Templates", [
        field("deps", "Install dependencies", "toggle", ["workspace"]),
      ]),
    ])
    const { container } = render(<Items target="worktree" />)
    await advance(NEW_WORKSPACE_DEBOUNCE_MS * 2)
    expect(container).toBeEmptyDOMElement()
    expect(backend.calls).toHaveLength(0)
  })

  it("sends each extension only its own fields' values", async () => {
    backend.answer(COMMAND, ok({ patch: {} }))
    show([
      extension("acme.one", "One", [field("first", "First", "toggle")]),
      extension("acme.two", "Two", [field("second", "Second", "toggle")]),
    ])
    render(<Items />)

    fireEvent.click(screen.getByRole("switch", { name: "First" }))
    await settle()
    fireEvent.click(screen.getByRole("switch", { name: "Second" }))
    await settle()

    const [one, two] = backend.callsTo(COMMAND)
    expect(one.args.instance).toBe("acme.one")
    expect(input(one)?.draft.values).toEqual({ first: true })
    expect(two.args.instance).toBe("acme.two")
    expect(input(two)?.draft.values).toEqual({ second: true })
  })

  it("drops a patch made for a draft another patch already changed", async () => {
    const first = backend.defer(COMMAND)
    const second = backend.defer(COMMAND)
    show([
      extension("acme.one", "One", [field("first", "First", "toggle")]),
      extension("acme.two", "Two", [field("second", "Second", "toggle")]),
    ])
    const onApplyPatch = vi.fn()
    render(<Items onApplyPatch={onApplyPatch} />)

    fireEvent.click(screen.getByRole("switch", { name: "First" }))
    fireEvent.click(screen.getByRole("switch", { name: "Second" }))
    first.resolve(ok({ patch: { branch: "from-one" } }))
    await settle()
    second.resolve(ok({ patch: { branch: "from-two" } }))
    await settle()

    expect(onApplyPatch).toHaveBeenCalledTimes(1)
    expect(onApplyPatch).toHaveBeenCalledWith({ branch: "from-one" })
  })

  it("does not apply a patch with nothing valid in it", async () => {
    backend.answer(
      COMMAND,
      ok({ patch: { path: "relative/dir", branch: "-oops" } })
    )
    show([extension("acme.one", "One", [field("first", "First", "toggle")])])
    const onApplyPatch = vi.fn()
    render(<Items onApplyPatch={onApplyPatch} />)

    fireEvent.click(screen.getByRole("switch", { name: "First" }))
    await settle()

    expect(backend.callsTo(COMMAND)).toHaveLength(1)
    expect(onApplyPatch).not.toHaveBeenCalled()
  })

  it("keeps only the path of a patch in the new-workspace form", async () => {
    backend.answer(
      COMMAND,
      ok({
        patch: { path: "/work/new", branch: "feature/x", baseRef: "main" },
      })
    )
    show([extension("acme.one", "One", [field("first", "First", "toggle")])])
    const onApplyPatch = vi.fn()
    render(
      <Items
        target="workspace"
        draft={{ target: "workspace", path: "/work" }}
        onApplyPatch={onApplyPatch}
      />
    )

    fireEvent.click(screen.getByRole("switch", { name: "First" }))
    await settle()

    expect(onApplyPatch).toHaveBeenCalledWith({ path: "/work/new" })
  })

  it("shows an extension's error under its field and keeps the others", async () => {
    backend.answer(COMMAND, (args: Record<string, unknown>) =>
      args.instance === "acme.one"
        ? { kind: "error", error: { code: -32000, message: "No token set" } }
        : ok({ patch: {} })
    )
    show([
      extension("acme.one", "One", [field("first", "First", "toggle")]),
      extension("acme.two", "Two", [field("second", "Second", "toggle")]),
    ])
    render(<Items />)

    fireEvent.click(screen.getByRole("switch", { name: "First" }))
    await settle()

    const one = screen.getByRole("group", { name: "One" })
    expect(
      within(one).getByText(m.applyFailed.replace("{message}", "No token set"))
    ).toBeInTheDocument()
    expect(screen.getByRole("switch", { name: "Second" })).toBeInTheDocument()
  })

  it("searches once after typing stops", async () => {
    vi.useFakeTimers()
    backend.answer(
      COMMAND,
      ok({ options: [{ value: 42, title: "Issue 42: Fix the build" }] })
    )
    show([
      extension("acme.issues", "Issues", [field("issue", "Issue", "search")]),
    ])
    render(<Items />)
    const box = screen.getByRole("searchbox", { name: "Issue" })

    fireEvent.change(box, { target: { value: "f" } })
    await advance(100)
    fireEvent.change(box, { target: { value: "fi" } })
    await advance(100)
    fireEvent.change(box, { target: { value: "fix" } })
    await advance(NEW_WORKSPACE_DEBOUNCE_MS - 1)
    expect(backend.callsTo(COMMAND)).toHaveLength(0)
    await advance(1)
    expect(backend.callsTo(COMMAND)).toHaveLength(1)
    expect(backend.lastCall(COMMAND)?.args).toMatchObject({
      kind: "newWorkspaceOptions",
      id: "issue",
    })
    expect(input(backend.lastCall(COMMAND))?.query).toBe("fix")
    await settle()

    expect(
      screen.getByRole("button", { name: "Issue 42: Fix the build" })
    ).toBeInTheDocument()
  })

  it("does not search while an input method is composing", async () => {
    vi.useFakeTimers()
    backend.answer(COMMAND, ok({ options: [] }))
    show([
      extension("acme.issues", "Issues", [field("issue", "Issue", "search")]),
    ])
    render(<Items />)
    const box = screen.getByRole("searchbox", { name: "Issue" })

    fireEvent.compositionStart(box)
    fireEvent.change(box, { target: { value: "xiu" } })
    await advance(NEW_WORKSPACE_DEBOUNCE_MS * 3)
    expect(backend.callsTo(COMMAND)).toHaveLength(0)

    fireEvent.change(box, { target: { value: "修" } })
    fireEvent.compositionEnd(box)
    await advance(NEW_WORKSPACE_DEBOUNCE_MS)
    expect(backend.callsTo(COMMAND)).toHaveLength(1)
    expect(input(backend.lastCall(COMMAND))?.query).toBe("修")
  })

  it("drops a search still waiting when a composition starts", async () => {
    vi.useFakeTimers()
    backend.answer(COMMAND, ok({ options: [] }))
    show([
      extension("acme.issues", "Issues", [field("issue", "Issue", "search")]),
    ])
    render(<Items />)
    const box = screen.getByRole("searchbox", { name: "Issue" })

    fireEvent.change(box, { target: { value: "a" } })
    await advance(100)
    fireEvent.compositionStart(box)
    fireEvent.change(box, { target: { value: "ab" } })
    await advance(NEW_WORKSPACE_DEBOUNCE_MS * 3)
    expect(backend.callsTo(COMMAND)).toHaveLength(0)
  })

  it("searches the same text again when the form changes", async () => {
    vi.useFakeTimers()
    backend.answer(COMMAND, (args: Record<string, unknown>) => {
      const draft = (args.input as { draft: NewWorkspaceDraft }).draft
      return ok({
        options: [{ value: draft.path, title: `Result for ${draft.path}` }],
      })
    })
    show([
      extension("acme.issues", "Issues", [field("issue", "Issue", "search")]),
    ])
    const draft: NewWorkspaceDraft = { target: "worktree", path: "/work/a" }
    const view = render(<Items draft={draft} />)

    fireEvent.change(screen.getByRole("searchbox", { name: "Issue" }), {
      target: { value: "fix" },
    })
    await advance(NEW_WORKSPACE_DEBOUNCE_MS)
    await settle()
    expect(
      screen.getByRole("button", { name: "Result for /work/a" })
    ).toBeInTheDocument()

    view.rerender(<Items draft={{ ...draft, path: "/work/b" }} />)
    // The old results are for the old form: hidden at once.
    expect(
      screen.queryByRole("button", { name: "Result for /work/a" })
    ).toBeNull()
    await advance(NEW_WORKSPACE_DEBOUNCE_MS)
    await settle()
    expect(backend.callsTo(COMMAND)).toHaveLength(2)
    expect(input(backend.lastCall(COMMAND))).toMatchObject({
      query: "fix",
      draft: { path: "/work/b" },
    })
    expect(
      screen.getByRole("button", { name: "Result for /work/b" })
    ).toBeInTheDocument()
  })

  it("lets a choice whose patch was dropped be chosen again", async () => {
    vi.useFakeTimers()
    let releasePick: (value: unknown) => void = () => {}
    let picks = 0
    backend.answer(COMMAND, (args: Record<string, unknown>) => {
      if (args.kind === "newWorkspaceOptions") {
        return ok({ options: [{ value: "only", title: "The only one" }] })
      }
      if (args.id === "first") return ok({ patch: { branch: "from-one" } })
      picks += 1
      if (picks === 1) {
        return new Promise((resolve) => {
          releasePick = resolve
        })
      }
      return ok({ patch: {} })
    })
    show([
      extension("acme.one", "One", [field("first", "First", "toggle")]),
      extension("acme.two", "Two", [field("pick", "Pick", "select")]),
    ])
    const onApplyPatch = vi.fn()
    render(<Items onApplyPatch={onApplyPatch} />)
    await advance(0)
    await settle()

    const pick = () => {
      fireEvent.keyDown(screen.getByRole("combobox", { name: "Pick" }), {
        key: "Enter",
      })
      fireEvent.click(screen.getByRole("option", { name: "The only one" }))
    }
    pick()
    fireEvent.click(screen.getByRole("switch", { name: "First" }))
    await settle()
    expect(onApplyPatch).toHaveBeenCalledWith({ branch: "from-one" })

    // The pick's patch was made for the draft before "First" changed it.
    releasePick(ok({ patch: { path: "/work/two" } }))
    await settle()
    expect(onApplyPatch).toHaveBeenCalledTimes(1)

    pick()
    await settle()
    expect(picks).toBe(2)
  })
})

describe("checkNewWorkspacePatch", () => {
  it("keeps an absolute path and a valid branch name", () => {
    expect(
      checkNewWorkspacePatch(
        { path: "  /home/me/repo-feature  ", branch: "feature/login-form" },
        "worktree"
      )
    ).toEqual({ path: "/home/me/repo-feature", branch: "feature/login-form" })
    expect(
      checkNewWorkspacePatch(
        { baseRef: "0123456789abcdef0123456789abcdef01234567" },
        "worktree"
      )
    ).toEqual({ baseRef: "0123456789abcdef0123456789abcdef01234567" })
    expect(checkNewWorkspacePatch({ baseRef: "HEAD" }, "worktree")).toEqual({
      baseRef: "HEAD",
    })
    expect(isValidGitRefName("release/2026.12")).toBe(true)
    expect(isValidGitRefName("修复/登录")).toBe(true)
  })

  it("drops a relative path, a path inside .git and an invalid branch name", () => {
    expect(
      checkNewWorkspacePatch({ path: "relative/dir" }, "worktree")
    ).toBeNull()
    expect(
      checkNewWorkspacePatch({ path: "/work/repo/.git/hooks" }, "worktree")
    ).toBeNull()
    expect(
      checkNewWorkspacePatch({ path: "/work/repo/.GIT" }, "worktree")
    ).toBeNull()
    expect(
      checkNewWorkspacePatch({ path: "/work/../etc" }, "worktree")
    ).toBeNull()
    expect(
      checkNewWorkspacePatch({ path: "/work/a\u0000b" }, "worktree")
    ).toBeNull()
    expect(
      checkNewWorkspacePatch({ branch: "bad..name" }, "worktree")
    ).toBeNull()
    expect(
      checkNewWorkspacePatch(
        { path: "relative", branch: "ok-branch" },
        "worktree"
      )
    ).toEqual({ branch: "ok-branch" })
    for (const name of [
      "",
      "@",
      "HEAD",
      "-x",
      "/x",
      "x/",
      "x.",
      "x.lock",
      "a/b.lock/c",
      "a//b",
      "a@{1}",
      "a b",
      "a\tb",
      "a~1",
      "a^",
      "a:b",
      "a?",
      "a*",
      "a[b",
      "a\\b",
      ".hidden",
      "a/.hidden",
    ]) {
      expect(checkNewWorkspacePatch({ branch: name }, "worktree")).toBeNull()
    }
    // Refs are checked as written; a path with a control character at its
    // end is refused rather than trimmed into shape.
    expect(checkNewWorkspacePatch({ baseRef: "\nmain" }, "worktree")).toBeNull()
    expect(checkNewWorkspacePatch({ branch: " main" }, "worktree")).toBeNull()
    expect(checkNewWorkspacePatch({ path: "/work/a\t" }, "worktree")).toBeNull()
    // Fields that are not strings, and fields the patch does not have.
    expect(
      checkNewWorkspacePatch(
        { path: 7, extra: "/x" } as unknown as NewWorkspacePatch,
        "worktree"
      )
    ).toBeNull()
  })

  it("keeps only the path for the new-workspace form", () => {
    expect(
      checkNewWorkspacePatch(
        { path: "/work/next", branch: "main", baseRef: "main" },
        "workspace"
      )
    ).toEqual({ path: "/work/next" })
    expect(
      checkNewWorkspacePatch({ branch: "main", baseRef: "main" }, "workspace")
    ).toBeNull()
  })

  it("accepts Windows drive and UNC paths and refuses a drive-relative one", () => {
    expect(isAcceptablePath("C:\\work\\repo-wt")).toBe(true)
    expect(isAcceptablePath("C:/work/repo-wt")).toBe(true)
    expect(isAcceptablePath("\\\\server\\share\\repo-wt")).toBe(true)
    expect(isAcceptablePath("C:work")).toBe(false)
    expect(isAcceptablePath("\\work")).toBe(false)
    expect(isAcceptablePath("C:\\work\\.git\\x")).toBe(false)
    expect(isAcceptablePath("C:\\work\\.git. \\x")).toBe(false)
    expect(isAcceptablePath("C:\\work\\..\\x")).toBe(false)
  })
})
