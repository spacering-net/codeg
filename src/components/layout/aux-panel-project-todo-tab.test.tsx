import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, expect, it, vi } from "vitest"
import en from "@/i18n/messages/en.json"
import { openTaskFromMessage } from "@/lib/task-from-message"
import { ProjectTodoTab } from "./aux-panel-project-todo-tab"

vi.mock("@/lib/task-from-message", () => ({ openTaskFromMessage: vi.fn() }))

const { items } = vi.hoisted(() => ({ items: [] as unknown[] }))

let nextId = 1

vi.mock("@/lib/transport", () => ({
  getTransport: () => ({
    call: async (_command: string, { request }: { request: Record<string, unknown> }) => {
      const entries = () => items as Array<Record<string, unknown>>
      if (request.action === "list") return { entries: [...entries()] }
      if (request.action === "add") {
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
  vi.mocked(openTaskFromMessage).mockClear()
})

it("adds, checks off, dispatches and deletes an item", async () => {
  const user = userEvent.setup()
  render(panel())
  await user.type(screen.getByRole("textbox", { name: "Add a to-do" }), "Ship it{enter}")
  const row = await screen.findByText("Ship it")
  const checkbox = screen.getByRole("checkbox", { name: "Ship it" })

  await user.click(screen.getByRole("button", { name: /Create a board task · Ship it/ }))
  expect(openTaskFromMessage).toHaveBeenCalledWith({ text: "Ship it", folderId: 1 })

  await user.click(checkbox)
  await vi.waitFor(() => expect(checkbox).toBeChecked())
  expect(row).toHaveClass("line-through")

  await user.click(screen.getByRole("button", { name: /Delete · Ship it/ }))
  expect(await screen.findByText("No to-dos yet")).toBeInTheDocument()
})
