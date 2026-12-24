import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import en from "@/i18n/messages/en.json"
import { openTaskFromMessage } from "@/lib/task-from-message"
import { ProjectTodoTab } from "./aux-panel-project-todo-tab"

vi.mock("@/lib/task-from-message", () => ({ openTaskFromMessage: vi.fn() }))

const { items, beforeAdd } = vi.hoisted(() => ({
  items: [] as unknown[],
  beforeAdd: vi.fn<() => Promise<void>>(),
}))

let nextId = 1

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({
    call: async (
      _command: string,
      { request }: { request: Record<string, unknown> }
    ) => {
      const entries = () => items as Array<Record<string, unknown>>
      if (request.action === "list") return { entries: [...entries()] }
      if (request.action === "add") {
        await beforeAdd()
        const item = {
          id: nextId++,
          text: request.text,
          done: false,
          sortOrder: entries().length + 1,
          planId: null,
          blockedBy: [],
          blocked: false,
        }
        items.push(item)
        return item
      }
      if (request.action === "update") {
        const item = entries().find((row) => row.id === request.id)
        if (item) Object.assign(item, { done: Boolean(request.done) })
        return item
      }
      if (request.action === "delete") {
        const at = entries().findIndex((row) => row.id === request.id)
        if (at >= 0) entries().splice(at, 1)
        return { deleted: true }
      }
      throw new Error("unexpected action")
    },
  }),
}))

function panel(projectKey = "1") {
  return (
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={en}>
      <ProjectTodoTab projectKey={projectKey} />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  items.length = 0
  nextId = 1
  beforeAdd.mockReset().mockResolvedValue(undefined)
  vi.mocked(openTaskFromMessage).mockClear()
})

it("adds, checks off, dispatches and deletes an item", async () => {
  const user = userEvent.setup()
  render(panel())
  const input = screen.getByRole("textbox", { name: "Add a to-do" })
  await vi.waitFor(() => expect(input).toBeEnabled())
  await user.type(input, "Ship it{enter}")
  const row = await screen.findByText("Ship it")
  const checkbox = screen.getByRole("checkbox", { name: "Ship it" })

  await user.click(
    screen.getByRole("button", { name: /Create a board task · Ship it/ })
  )
  expect(openTaskFromMessage).toHaveBeenCalledWith({
    text: "Ship it",
    folderId: 1,
  })

  await user.click(checkbox)
  await vi.waitFor(() => expect(checkbox).toBeChecked())
  expect(row).toHaveClass("line-through")

  await user.click(screen.getByRole("button", { name: /Delete · Ship it/ }))
  expect(await screen.findByText("No to-dos yet")).toBeInTheDocument()
})

it("keeps the draft when the add request fails", async () => {
  const user = userEvent.setup()
  beforeAdd.mockRejectedValueOnce(new Error("write failed"))
  render(panel())
  const input = screen.getByRole("textbox", { name: "Add a to-do" })
  await vi.waitFor(() => expect(input).toBeEnabled())
  await user.type(input, "Retry me{enter}")
  expect(await screen.findByRole("alert")).toBeInTheDocument()
  expect(input).toHaveValue("Retry me")
  await user.click(screen.getByRole("button", { name: "Add" }))
  expect(await screen.findByText("Retry me")).toBeInTheDocument()
  expect(input).toHaveValue("")
})
