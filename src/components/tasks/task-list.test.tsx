import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { WorkTask } from "@/lib/types"

const drawn = vi.hoisted(() => ({ ids: [] as number[] }))
vi.mock("./task-row", () => {
  const Row = ({ task }: { task: { id: number; title: string } }) => {
    drawn.ids.push(task.id)
    return <div>{task.title}</div>
  }
  return {
    TASK_LIST_CELLS: {},
    TASK_LIST_LINE: "",
    TaskRow: Row,
    TaskRowStacked: Row,
  }
})

import { TaskList } from "./task-list"

const task = (id: number) => ({ id, folder_id: 1, title: `t${id}` }) as WorkTask
const stable = {
  folderNames: new Map([[1, "repo"]]),
  now: 0,
  mergeQueueRanks: new Map<number, number>(),
  filtered: false,
  onClearFilter: () => {},
  onOpen: () => {},
  handlersFor: () => ({}) as never,
}
const tree = (tasks: WorkTask[], stacked: boolean) => (
  <NextIntlClientProvider locale="en" messages={enMessages}>
    <TaskList {...stable} tasks={tasks} stacked={stacked} />
  </NextIntlClientProvider>
)

describe("TaskList", () => {
  it("draws only the row that changed", () => {
    const [one, two] = [task(1), task(2)]
    const { rerender } = render(tree([one, two], true))
    drawn.ids = []
    rerender(tree([one, { ...two, title: "moved on" }], true))
    expect(screen.getByText("moved on")).toBeInTheDocument()
    expect(drawn.ids).toEqual([2])
  })

  it("has a card and a column header, but not on a phone", () => {
    const { container, rerender } = render(tree([task(1)], false))
    expect(container.querySelector(".ws-msg-card")).not.toBeNull()
    expect(screen.getByText(enMessages.Tasks.listColStatus)).toBeInTheDocument()
    rerender(tree([task(1)], true))
    expect(container.querySelector(".ws-msg-card")).toBeNull()
    expect(screen.queryByText(enMessages.Tasks.listColStatus)).toBeNull()
    expect(
      container.querySelector('[class*="mobile-tabbar-inset"]')
    ).not.toBeNull()
  })
})
