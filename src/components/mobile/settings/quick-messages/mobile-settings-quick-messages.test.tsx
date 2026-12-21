import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import { useCallback, useState, type ReactNode } from "react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

// jsdom has no layout, so Motion can never decide that a dragged row crossed
// its neighbour. The fake keeps what matters here — the order the group
// reports while a drag is live, and the release that ends it — and hands
// both to the test to drive.
const motion = vi.hoisted(() => ({
  onReorder: null as ((next: unknown[]) => void) | null,
  values: [] as unknown[],
  dragEnd: null as (() => void) | null,
}))

vi.mock("motion/react", async () => {
  const { useLayoutEffect } = await import("react")
  const MOTION_ONLY = new Set([
    "as",
    "axis",
    "values",
    "onReorder",
    "value",
    "drag",
    "dragListener",
    "dragControls",
    "dragMomentum",
    "layout",
    "onDragStart",
    "onDragEnd",
  ])
  const domProps = (props: Record<string, unknown>) =>
    Object.fromEntries(
      Object.entries(props).filter(([key]) => !MOTION_ONLY.has(key))
    )
  function Group(
    props: Record<string, unknown> & {
      children?: ReactNode
      values: unknown[]
      onReorder: (next: unknown[]) => void
    }
  ) {
    const { onReorder, values } = props
    useLayoutEffect(() => {
      motion.onReorder = onReorder
      motion.values = values
    })
    return <ul {...domProps(props)}>{props.children}</ul>
  }
  function Item(
    props: Record<string, unknown> & {
      children?: ReactNode
      onDragEnd?: () => void
    }
  ) {
    const { onDragEnd } = props
    useLayoutEffect(() => {
      motion.dragEnd = onDragEnd ?? null
    })
    return <li {...domProps(props)}>{props.children}</li>
  }
  return {
    Reorder: { Group, Item },
    useDragControls: () => ({ start: () => {} }),
  }
})

vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  quickMessagesList: vi.fn(),
  quickMessagesCreate: vi.fn(),
  quickMessagesUpdate: vi.fn(),
  quickMessagesDelete: vi.fn(),
  quickMessagesReorder: vi.fn(),
}))

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import {
  quickMessagesCreate,
  quickMessagesDelete,
  quickMessagesList,
  quickMessagesReorder,
} from "@/lib/api"
import type { QuickMessage } from "@/lib/types"

import { MobileLayoutProvider, type MobileLayout } from "../../mobile-layout"
import MobileSettingsQuickMessages, {
  quickMessageIdOf,
} from "./mobile-settings-quick-messages"

function msg(id: number, title: string, content = ""): QuickMessage {
  return {
    id,
    title,
    content,
    sort_order: id,
    created_at: "",
    updated_at: "",
  }
}

/** The screen's history, as the navigator keeps it: `openSub` a new entry,
 *  `replaceSub` this one swapped, `back` one off. */
function Harness({ initial, log }: { initial: string | null; log: string[] }) {
  const [stack, setStack] = useState<(string | null)[]>([initial])
  const openSub = useCallback(
    (sub: string | null) => {
      log.push(`open:${sub}`)
      setStack((s) => [...s, sub])
    },
    [log]
  )
  const replaceSub = useCallback(
    (sub: string | null) => {
      log.push(`replace:${sub}`)
      setStack((s) => [...s.slice(0, -1), sub])
    },
    [log]
  )
  const back = useCallback(() => {
    log.push("back")
    setStack((s) => (s.length > 1 ? s.slice(0, -1) : s))
  }, [log])
  return (
    <MobileSettingsQuickMessages
      sub={stack[stack.length - 1]}
      openSub={openSub}
      replaceSub={replaceSub}
      back={back}
    />
  )
}

function renderScreen({
  initial = null,
  layout = "compact",
}: { initial?: string | null; layout?: MobileLayout } = {}) {
  const log: string[] = []
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileUiProvider>
        <MobileLayoutProvider layout={layout}>
          <Harness initial={initial} log={log} />
        </MobileLayoutProvider>
      </MobileUiProvider>
    </NextIntlClientProvider>
  )
  return log
}

const row = (name: string) =>
  screen.getByRole("button", { name: new RegExp(`^${name}`) })

beforeEach(() => {
  vi.clearAllMocks()
  motion.onReorder = null
  motion.values = []
  motion.dragEnd = null
  vi.mocked(quickMessagesList).mockResolvedValue([
    msg(1, "Alpha", "first"),
    msg(2, "Beta", "second"),
  ])
  vi.mocked(quickMessagesDelete).mockResolvedValue(undefined)
  vi.mocked(quickMessagesReorder).mockResolvedValue(undefined)
})

describe("quickMessageIdOf", () => {
  it("reads a message id and nothing else", () => {
    expect(quickMessageIdOf("12")).toBe(12)
    expect(quickMessageIdOf(null)).toBeNull()
    expect(quickMessageIdOf("abc")).toBeNull()
    expect(quickMessageIdOf("1.5")).toBeNull()
    expect(quickMessageIdOf("-3")).toBeNull()
  })
})

describe("MobileSettingsQuickMessages", () => {
  it("lists the messages and opens none by itself", async () => {
    renderScreen()
    expect(await screen.findByText("Alpha")).toBeInTheDocument()
    expect(screen.getByText("Beta")).toBeInTheDocument()
    expect(
      screen.getByRole("heading", { name: "Quick Messages" })
    ).toBeInTheDocument()
    expect(screen.queryByLabelText("Title")).toBeNull()
    // No drag handles outside the order mode.
    expect(screen.queryByRole("button", { name: /Drag to reorder/ })).toBeNull()
  })

  it("drills into a message and back, its unsaved text waiting", async () => {
    const log = renderScreen()
    await screen.findByText("Alpha")

    fireEvent.click(row("Alpha"))
    expect(log).toEqual(["open:1"])
    expect(screen.getByLabelText("Title")).toHaveValue("Alpha")
    expect(screen.getByRole("heading", { name: "Alpha" })).toBeInTheDocument()

    fireEvent.change(screen.getByLabelText("Content"), {
      target: { value: "draft" },
    })
    fireEvent.click(screen.getByRole("button", { name: "Back" }))
    expect(log).toEqual(["open:1", "back"])
    expect(screen.queryByLabelText("Title")).toBeNull()

    fireEvent.click(row("Alpha"))
    expect(screen.getByLabelText("Content")).toHaveValue("draft")
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled()
  })

  it("opens a new message straight into its editor", async () => {
    vi.mocked(quickMessagesCreate).mockResolvedValue(msg(3, ""))
    const log = renderScreen()
    await screen.findByText("Alpha")

    fireEvent.click(screen.getByRole("button", { name: "New" }))

    expect(await screen.findByLabelText("Title")).toHaveValue("")
    expect(log).toEqual(["open:3"])
    expect(
      screen.getByRole("heading", { name: "Untitled" })
    ).toBeInTheDocument()
  })

  it("edits the order in a mode of its own and saves it", async () => {
    const log = renderScreen()
    await screen.findByText("Alpha")

    fireEvent.click(screen.getByRole("button", { name: "Edit order" }))
    expect(
      screen.getByRole("button", {
        name: "Drag to reorder quick message: Alpha",
      })
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "New" })).toBeNull()

    // A tap on a row opens nothing while the order is edited.
    fireEvent.click(screen.getByText("Beta"))
    expect(log).toEqual([])

    // A drag: Beta over Alpha, then let go.
    act(() => motion.onReorder?.([...motion.values].reverse()))
    act(() => motion.dragEnd?.())
    await waitFor(() =>
      expect(quickMessagesReorder).toHaveBeenCalledWith([2, 1])
    )

    fireEvent.click(screen.getByRole("button", { name: "Done" }))
    // Nothing left unsaved, so Done saves nothing more.
    expect(quickMessagesReorder).toHaveBeenCalledTimes(1)
    expect(screen.getByRole("button", { name: "Edit order" })).toBeVisible()
    const items = screen.getAllByRole("listitem")
    expect(items.map((item) => item.textContent)).toEqual([
      expect.stringContaining("Beta"),
      expect.stringContaining("Alpha"),
    ])
  })

  it("saves an order still pending when Done is pressed", async () => {
    renderScreen()
    await screen.findByText("Alpha")

    fireEvent.click(screen.getByRole("button", { name: "Edit order" }))
    act(() => motion.onReorder?.([...motion.values].reverse()))
    fireEvent.click(screen.getByRole("button", { name: "Done" }))

    await waitFor(() =>
      expect(quickMessagesReorder).toHaveBeenCalledWith([2, 1])
    )
  })

  it("drops back to the list from a message that is not there", async () => {
    const log = renderScreen({ initial: "99" })
    await waitFor(() => expect(log).toEqual(["replace:null"]))
    expect(row("Alpha")).toBeInTheDocument()
    expect(screen.queryByLabelText("Title")).toBeNull()
  })

  it("goes back to the list once the open message is deleted", async () => {
    const log = renderScreen({ initial: "1" })
    expect(await screen.findByLabelText("Title")).toHaveValue("Alpha")

    fireEvent.click(screen.getByRole("button", { name: "Delete" }))
    fireEvent.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", {
        name: "Delete",
      })
    )

    await waitFor(() => expect(log).toEqual(["replace:null"]))
    expect(quickMessagesDelete).toHaveBeenCalledWith(1)
    expect(row("Beta")).toBeInTheDocument()
    expect(screen.queryByText("Alpha")).toBeNull()
  })

  it("lays the list and editor side by side on a wide screen", async () => {
    const log = renderScreen({ layout: "wide" })
    // The desktop's way: the first message open from the start.
    expect(await screen.findByLabelText("Title")).toHaveValue("Alpha")
    expect(screen.getByText("Beta")).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Edit order" })).toBeNull()

    fireEvent.click(screen.getByText("Beta"))
    expect(screen.getByLabelText("Title")).toHaveValue("Beta")
    // Picked in place: no drill-down to go back out of.
    expect(log).toEqual([])
  })
})
