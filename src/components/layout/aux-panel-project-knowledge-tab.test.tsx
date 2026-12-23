import { render, screen, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import en from "@/i18n/messages/en.json"
import { ATTACH_REFERENCE_TO_SESSION_EVENT } from "@/lib/session-attachment-events"
import {
  ProjectKnowledgeTab,
  type ProjectKnowledgeEntry,
} from "./aux-panel-project-knowledge-tab"

const { entries, setMode } = vi.hoisted(() => ({
  setMode: vi.fn<() => Promise<void>>(),
  entries: new Map<string, ProjectKnowledgeEntry[]>(),
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({
    call: async (
      _command: string,
      {
        folderId,
        request,
      }: {
        folderId: number
        request: {
          kind: string
          action: string
          id?: string
          body?: string
          query?: string
        }
      }
    ) => {
      const key = folderId + request.kind
      const items = entries.get(key) ?? []
      if (request.action === "list")
        return {
          entries: items.filter((item) =>
            item.body.includes(request.query ?? "")
          ),
          nextOffset: null,
        }
      if (request.action === "set_repo_mode") return setMode()
      if (request.action === "read")
        return items.find((item) => item.id === request.id)
      if (request.action === "delete") {
        entries.set(
          key,
          items.filter((item) => item.id !== request.id)
        )
        return { deleted: true }
      }
      const body = request.body ?? ""
      const entry = {
        id: request.id ?? "335dcbfe-278d-4ffd-affa-5ddc68fd6148",
        body,
        title: (body.split("\n")[0] ?? "").replace(/^# /, ""),
        updatedAt: new Date().toISOString(),
      }
      entries.set(key, [entry, ...items.filter((item) => item.id !== entry.id)])
      return entry
    },
  }),
}))

function panel(projectKey = "1", sessionTabId?: string) {
  return (
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={en}>
      <ProjectKnowledgeTab
        projectKey={projectKey}
        sessionTabId={sessionTabId}
      />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  entries.clear()
  setMode.mockReset()
})

it("keeps the repository mode error after refreshing the list", async () => {
  const user = userEvent.setup()
  setMode.mockRejectedValueOnce(new Error("write failed"))
  render(panel())
  const toggle = screen.getByRole("switch", { name: "In repository" })
  await vi.waitFor(() => expect(toggle).toBeEnabled())
  await user.click(toggle)
  expect(await screen.findByRole("alert")).toBeInTheDocument()
  expect(toggle).not.toBeChecked()
  expect(toggle).toBeEnabled()
  expect(setMode).toHaveBeenCalledTimes(1)
})

it("adds a saved note to the selected session draft", async () => {
  const user = userEvent.setup()
  const append = vi.fn()
  window.addEventListener(ATTACH_REFERENCE_TO_SESSION_EVENT, append, {
    once: true,
  })
  render(panel("1", "session-a"))
  await user.click(screen.getByRole("button", { name: "New note" }))
  await user.type(
    screen.getByRole("textbox", { name: "Write a note" }),
    "Check recovery"
  )
  await user.type(
    screen.getByRole("textbox", { name: "Write a note" }),
    "{enter}{enter}**Verified**"
  )
  await user.click(screen.getByRole("button", { name: "Save" }))
  expect(
    await screen.findByText("Verified", {
      selector: '[data-streamdown="strong"]',
    })
  ).toBeInTheDocument()
  await user.click(screen.getByRole("button", { name: "Add to Chat" }))
  expect(append).toHaveBeenCalledWith(
    expect.objectContaining({
      detail: {
        tabId: "session-a",
        label: "Check recovery",
        uri: "codeg://knowledge/note/335dcbfe-278d-4ffd-affa-5ddc68fd6148",
      },
    })
  )
})

it("creates, searches, edits and deletes one note at a time", async () => {
  const user = userEvent.setup()
  render(panel())
  await user.click(screen.getByRole("button", { name: "New note" }))
  await user.type(
    screen.getByRole("textbox", { name: "Write a note" }),
    "Check offline recovery"
  )
  await user.click(screen.getByRole("button", { name: "Save" }))
  await user.click(screen.getByRole("button", { name: "Edit" }))
  await user.type(
    screen.getByRole("textbox", { name: "Write a note" }),
    " before release"
  )
  await user.click(screen.getByRole("button", { name: "Save" }))
  await user.click(screen.getByRole("button", { name: "Back" }))
  await user.type(screen.getByRole("searchbox"), "before release")
  await user.click(
    await screen.findByRole("button", {
      name: /check offline recovery before release/i,
    })
  )
  await user.click(screen.getByRole("button", { name: "Delete" }))
  await user.click(
    within(screen.getByRole("alertdialog")).getByRole("button", {
      name: "Delete",
    })
  )
  expect(
    screen.queryByRole("button", { name: /check offline recovery/i })
  ).not.toBeInTheDocument()
})

it("previews a Markdown plan, retains it on remount, and isolates projects", async () => {
  const user = userEvent.setup()
  const { rerender } = render(panel())
  await user.click(screen.getByRole("tab", { name: "Plans" }))
  await user.click(screen.getByRole("button", { name: "New plan" }))
  await user.type(
    screen.getByRole("textbox", { name: "Write your plan in Markdown" }),
    "# Release plan{enter}{enter}Check offline recovery"
  )
  await user.click(screen.getByRole("tab", { name: "Preview" }))
  expect(screen.getByRole("tabpanel", { name: "Preview" })).toHaveTextContent(
    "Check offline recovery"
  )
  await user.click(screen.getByRole("button", { name: "Save" }))
  expect(
    await screen.findByRole("heading", { name: "Release plan" })
  ).toBeInTheDocument()

  rerender(panel("2"))
  await user.click(screen.getByRole("tab", { name: "Plans" }))
  expect(screen.getByText("No plans yet")).toBeInTheDocument()
  rerender(panel())
  await user.click(screen.getByRole("tab", { name: "Plans" }))
  expect(
    await screen.findByRole("button", { name: /release plan/i })
  ).toBeInTheDocument()
})

it.each([
  { kind: "note", tab: "Notes" },
  { kind: "plan", tab: "Plans" },
])("shows the last update date and time for a $kind", async ({ kind, tab }) => {
  const user = userEvent.setup()
  entries.set("1" + kind, [
    {
      id: "1",
      title: "Release review",
      body: "Release review",
      updatedAt: "2026-11-26T09:43:00Z",
    },
  ])
  render(panel())
  await user.click(screen.getByRole("tab", { name: tab }))
  const row = await screen.findByRole("button", { name: /release review/i })
  expect(row).toHaveTextContent("Nov 26, 2026, 9:43 AM")
  await user.click(row)
  expect(screen.getByText("Nov 26, 2026, 9:43 AM")).toBeInTheDocument()
})

it("shows localized and custom status badges for plans with a status line", async () => {
  const user = userEvent.setup()
  const updatedAt = "2026-11-26T09:43:00Z"
  entries.set("1plan", [
    {
      id: "1",
      title: "Release plan",
      body: "# Release plan\n状态：执行中",
      updatedAt,
      state: "doing",
      stateLabel: "执行中",
    },
    {
      id: "2",
      title: "Review plan",
      body: "# Review plan\nStatus: Waiting on review",
      updatedAt,
      state: "unknown",
      stateLabel: "Waiting on review",
    },
    {
      id: "3",
      title: "Legacy plan",
      body: "# Legacy plan",
      updatedAt,
      state: "todo",
      stateLabel: null,
    },
  ])
  render(panel())
  await user.click(screen.getByRole("tab", { name: "Plans" }))
  const release = await screen.findByRole("button", { name: /release plan/i })
  const review = screen.getByRole("button", { name: /review plan/i })
  const legacy = screen.getByRole("button", { name: /legacy plan/i })
  expect(
    within(release).getByText("In progress").closest('[data-slot="badge"]')
  ).toBeInTheDocument()
  expect(
    within(review).getByText("Waiting on review").closest('[data-slot="badge"]')
  ).toBeInTheDocument()
  expect(legacy.querySelector('[data-slot="badge"]')).toBeNull()
})
