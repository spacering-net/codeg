import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useEffect, type ReactNode, type RefObject } from "react"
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

// jsdom lays nothing out, so virtua would mount no row and OverlayScrollbars
// no viewport: the scroll area hands one over, and the Virtualizer mounts the
// first `MOUNTED` rows once it is bound to it.
const MOUNTED = 10
vi.mock("@/components/ui/scroll-area", () => ({
  ScrollArea: ({
    children,
    onViewportRef,
  }: {
    children: ReactNode
    onViewportRef?: (element: HTMLElement | null) => void
  }) => {
    useEffect(() => {
      onViewportRef?.(document.createElement("div"))
      return () => onViewportRef?.(null)
    }, [onViewportRef])
    return <div>{children}</div>
  },
}))
vi.mock("virtua", () => ({
  Virtualizer: ({
    data,
    children,
    scrollRef,
  }: {
    data: unknown[]
    children: (item: unknown, index: number) => ReactNode
    scrollRef: RefObject<HTMLElement | null>
  }) => (
    <div>{scrollRef.current ? data.slice(0, MOUNTED).map(children) : null}</div>
  ),
}))

import { TaskList } from "./task-list"

const task = (id: number, status: WorkTask["status"] = "todo") =>
  ({ id, folder_id: 1, title: `t${id}`, status }) as WorkTask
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

  it.each([true, false])(
    "leaves which rows are mounted to the virtualizer (stacked: %s)",
    (stacked) => {
      drawn.ids = []
      const tasks = Array.from({ length: 500 }, (_, i) => task(i + 1))
      render(tree(tasks, stacked))
      // A phone's first item is its section's heading.
      expect(new Set(drawn.ids).size).toBe(stacked ? MOUNTED - 1 : MOUNTED)
      expect(screen.getByText("t1")).toBeInTheDocument()
      expect(screen.queryByText("t500")).toBeNull()
    }
  )

  it("rules the table's rows apart, but not a phone's", () => {
    const tasks = [task(1), task(2), task(3)]
    const { container, rerender } = render(tree(tasks, false))
    const rules = () =>
      ["t1", "t2", "t3"].map((title) =>
        screen.getByText(title).parentElement!.classList.contains("border-b")
      )
    expect(rules()).toEqual([true, true, false])
    rerender(tree(tasks, true))
    expect(rules()).toEqual([false, false, false])
    expect(container.querySelector(".divide-y")).toBeNull()
  })

  it("sets a phone's rows under their statuses, what waits on you first", () => {
    const all = [task(1, "done"), task(2), task(3, "review"), task(4, "failed")]
    const { container, rerender } = render(tree(all, true))
    const lines = () => container.textContent
    const { colAttention, colTodo, colInProgress, colDone } = enMessages.Tasks
    expect(lines()).toBe(`${colAttention}2t3t4${colTodo}1t2${colDone}1t1`)
    // One that moves on goes to the next section, and an emptied one goes.
    const next = [task(1, "done"), task(2, "running"), task(3, "review")]
    rerender(tree(next, true))
    expect(lines()).toBe(`${colAttention}1t3${colInProgress}1t2${colDone}1t1`)
    // The table has a column for it.
    rerender(tree(next, false))
    expect(screen.queryByRole("heading")).toBeNull()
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
