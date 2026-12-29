import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  within,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { useRef, type ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { ConversationFindMatch } from "@/lib/api/conversation-search"
import {
  DEFAULT_SHORTCUTS,
  writeShortcutSettings,
} from "@/lib/keyboard-shortcuts"
import type { JumpTarget } from "@/stores/conversation-jump-store"
import {
  resetConversationRuntimeStore,
  transcriptFromSnapshot,
  useConversationRuntimeStore,
} from "@/stores/conversation-runtime-store"
import {
  applyFixtureEvents,
  completeTurnEvents,
  FIXTURE_CONNECTION,
  fixtureTranscript,
  replyItem,
  runtimeSession,
  seedRuntimeSessions,
  userItem,
} from "./__fixtures__/runtime-session"

const { find, workspace } = vi.hoisted(() => ({
  find: vi.fn(),
  workspace: { view: null as object | null },
}))

vi.mock("@/lib/api/conversation-search", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api/conversation-search")>()),
  findInConversation: find,
}))
vi.mock("@/contexts/workspace-context", () => ({
  useOptionalWorkspaceView: () => workspace.view,
}))

import { ConversationFind } from "./conversation-find-bar"
import { FIND_DEBOUNCE_MS } from "./conversation-finder"

const CID = 31
const OTHER = 32

const match = (
  itemId: string,
  turnIndex: number,
  count = 1
): ConversationFindMatch => ({
  place: { turn_index: turnIndex, item_id: itemId },
  role: "owner",
  count,
})
const FIRST = match("u1", 0)
const SECOND = match("a1", 0, 3)
const THIRD = match("u2", 1)

const goTo = vi.fn<(target: JumpTarget) => () => void>(() => () => {})

/** A conversation's tab: its thread's corner, and its composer. */
function Tab({
  id = CID,
  rowId = id,
  active = true,
  shown = true,
}: {
  id?: number
  rowId?: number | null
  active?: boolean
  shown?: boolean
}) {
  const barRef = useRef<HTMLDivElement | null>(null)
  return (
    <section data-tile-scroll-item="" aria-label={`Conversation ${id}`}>
      <ConversationFind
        conversationId={id}
        rowId={rowId}
        active={active}
        shown={shown}
        goTo={goTo}
        barRef={barRef}
      />
      <div className="codeg-composer-chrome">
        <div
          contentEditable="true"
          suppressContentEditableWarning
          data-testid={`composer-${id}`}
        />
      </div>
    </section>
  )
}

const page = (children: ReactNode) => (
  <NextIntlClientProvider locale="en" messages={enMessages}>
    {children}
  </NextIntlClientProvider>
)

/** Press ⌘F in `target`; whether the page left the key to the browser. */
const pressFind = (target: Element = document.body): boolean =>
  fireEvent.keyDown(target, { key: "f", metaKey: true })

const bar = () => screen.queryByRole("search")
const input = () => within(screen.getByRole("search")).getByRole("textbox")
const status = () =>
  screen.getByRole("search").querySelector("[aria-live]")!.textContent
const button = (name: string) => screen.getByRole("button", { name })

const rest = (ms = FIND_DEBOUNCE_MS) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })

async function look(words: string): Promise<void> {
  fireEvent.change(input(), { target: { value: words } })
  await rest()
}

const wentTo = () =>
  goTo.mock.calls.map(([target]) => ("place" in target ? target.place : null))

/** A first turn that ended, and a second that runs. */
function seedRunning(): void {
  seedRuntimeSessions(
    runtimeSession(CID, {
      transcript: fixtureTranscript(
        [
          { turn_id: "t1", attempt: 1, stop_reason: "end_turn" },
          { turn_id: "t2", attempt: 1 },
        ],
        [
          userItem("u1", "t1", "Question u1"),
          replyItem("a1", "t1", "Reply a1", "completed"),
          userItem("u2", "t2", "Question u2"),
          replyItem("a2", "t2", "So"),
        ]
      ),
    })
  )
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.spyOn(console, "warn").mockImplementation(() => {})
  localStorage.clear()
  resetConversationRuntimeStore()
  workspace.view = null
  goTo.mockReset()
  find.mockReset()
  find.mockResolvedValue([FIRST, SECOND, THIRD])
})

afterEach(() => {
  cleanup()
  localStorage.clear()
  resetConversationRuntimeStore()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

describe("opening and closing", () => {
  it("opens from the composer, with the focus in it", () => {
    render(page(<Tab />))
    expect(bar()).toBeNull()
    const composer = screen.getByTestId(`composer-${CID}`)
    composer.focus()
    expect(pressFind(composer)).toBe(false)
    expect(document.activeElement).toBe(input())
  })

  it("takes the focus back and selects what is there", async () => {
    render(page(<Tab />))
    pressFind()
    await look("cache")
    screen.getByTestId(`composer-${CID}`).focus()
    pressFind(screen.getByTestId(`composer-${CID}`))

    const field = input() as HTMLInputElement
    expect(document.activeElement).toBe(field)
    expect(field.value).toBe("cache")
    expect([field.selectionStart, field.selectionEnd]).toEqual([0, 5])
  })

  it.each([
    ["Escape", () => fireEvent.keyDown(input(), { key: "Escape" })],
    ["its button", () => fireEvent.click(button("Close"))],
  ])("closes with %s, back to the composer", async (_, close) => {
    render(page(<Tab />))
    pressFind()
    await look("cache")
    close()
    expect(bar()).toBeNull()
    expect(document.activeElement).toBe(screen.getByTestId(`composer-${CID}`))

    pressFind()
    expect((input() as HTMLInputElement).value).toBe("")
    expect(status()).toBe("")
  })

  it("tells the thread how much of it is covered while it is open", () => {
    render(page(<Tab />))
    const tab = screen.getByRole("region")
    const covered = () => tab.style.getPropertyValue("--thread-covered")
    expect(covered()).toBe("")
    pressFind()
    expect(covered()).toBe("0px")
    fireEvent.click(button("Close"))
    expect(covered()).toBe("")
  })

  it("opens with the key it was given in the settings", () => {
    render(page(<Tab />))
    act(() =>
      writeShortcutSettings({
        ...DEFAULT_SHORTCUTS,
        find_in_conversation: "mod+shift+y",
      })
    )
    expect(pressFind()).toBe(true)
    expect(bar()).toBeNull()
    fireEvent.keyDown(document.body, {
      key: "Y",
      metaKey: true,
      shiftKey: true,
    })
    expect(bar()).not.toBeNull()
  })

  it("isn't there for a draft, or on a phone", () => {
    const { rerender } = render(page(<Tab id={-5} rowId={null} />))
    expect(pressFind()).toBe(true)
    expect(bar()).toBeNull()

    rerender(
      page(
        <MobileUiProvider>
          <Tab />
        </MobileUiProvider>
      )
    )
    expect(pressFind()).toBe(true)
    expect(bar()).toBeNull()
  })
})

describe("whose key it is", () => {
  it.each([
    ["a terminal", <div key="a" data-terminal-panel-region="true" />],
    ["a terminal in a tab", <div key="b" className="xterm" />],
    ["a code editor", <div key="c" className="monaco-editor" />],
    ["the browser", <div key="d" data-browser-tab-view="" />],
    ["a dialog", <div key="e" role="dialog" />],
    ["an alert", <div key="f" role="alertdialog" />],
    ["the file pane", <div key="g" data-workspace-pane="files" />],
  ])("is left alone in %s", (_, place) => {
    const { container } = render(
      page(
        <>
          <Tab />
          <div data-testid="there">{place}</div>
        </>
      )
    )
    const field = document.createElement("textarea")
    container
      .querySelector('[data-testid="there"]')!
      .firstElementChild!.append(field)
    expect(pressFind(field)).toBe(true)
    expect(bar()).toBeNull()
  })

  it("is left to whoever took it first", () => {
    render(
      page(
        <>
          <Tab />
          <div
            data-testid="viewer"
            onKeyDown={(event) => event.preventDefault()}
          />
        </>
      )
    )
    pressFind(screen.getByTestId("viewer"))
    expect(bar()).toBeNull()
  })

  it("goes by the pane used last when the focus is in neither", () => {
    workspace.view = {
      mode: "fusion",
      activePane: "files",
      filesMaximized: false,
      conversationMaximized: false,
    }
    const { rerender } = render(page(<Tab />))
    expect(pressFind()).toBe(true)
    expect(bar()).toBeNull()

    workspace.view = { ...workspace.view, activePane: "conversation" }
    // Another view: the same props would not draw it anew.
    rerender(page(<Tab key="again" />))
    expect(pressFind()).toBe(false)
    expect(bar()).not.toBeNull()
  })

  it("goes to the active one of two conversations", () => {
    const split = (active: number) =>
      page(
        <>
          <Tab id={CID} active={active === CID} />
          <Tab id={OTHER} active={active === OTHER} />
        </>
      )
    const { rerender } = render(split(OTHER))
    pressFind()
    const [left, right] = [CID, OTHER].map((id) =>
      within(screen.getByRole("region", { name: `Conversation ${id}` }))
    )
    expect(left.queryByRole("search")).toBeNull()
    expect(right.queryByRole("search")).not.toBeNull()

    // Working in the other one beside it doesn't close it.
    rerender(split(CID))
    expect(right.queryByRole("search")).not.toBeNull()
    pressFind()
    expect(left.queryByRole("search")).not.toBeNull()
  })
})

describe("what it finds", () => {
  it("goes from message to message, around the ends", async () => {
    render(page(<Tab />))
    pressFind()
    await look(" cache ")
    expect(find.mock.calls).toEqual([[CID, "cache", null]])
    expect(status()).toBe("3 / 3")

    fireEvent.click(button("Next match"))
    expect(status()).toBe("1 / 3")
    fireEvent.keyDown(input(), { key: "Enter" })
    expect(status()).toBe("2 / 3" + "3 places")
    fireEvent.click(button("Previous match"))
    fireEvent.keyDown(input(), { key: "Enter", shiftKey: true })
    expect(status()).toBe("3 / 3")
    expect(wentTo()).toEqual([
      THIRD.place,
      FIRST.place,
      SECOND.place,
      FIRST.place,
      THIRD.place,
    ])
  })

  it("says so when there is nothing", async () => {
    find.mockResolvedValue([])
    render(page(<Tab />))
    pressFind()
    await look("cache")
    expect(status()).toBe("Not found")
    expect(goTo).not.toHaveBeenCalled()
  })

  it("says so when it failed, and tries again on Enter", async () => {
    find.mockRejectedValueOnce(new Error("offline"))
    render(page(<Tab />))
    pressFind()
    await look("cache")
    expect(status()).toBe("Search failed")

    fireEvent.keyDown(input(), { key: "Enter" })
    await rest(0)
    expect(status()).toBe("3 / 3")
    expect(wentTo()).toEqual([THIRD.place])
  })

  it("keeps to the newer words when the older come later", async () => {
    let answerFirst: (matches: ConversationFindMatch[]) => void = () => {}
    find.mockReturnValueOnce(
      new Promise<ConversationFindMatch[]>((resolve) => {
        answerFirst = resolve
      })
    )
    render(page(<Tab />))
    pressFind()
    await look("one")
    find.mockResolvedValue([FIRST])
    await look("two")
    answerFirst([FIRST, SECOND, THIRD])
    await rest()
    expect(status()).toBe("1 / 1")
    expect(wentTo()).toEqual([FIRST.place])
  })

  it("waits for a word to be composed", async () => {
    render(page(<Tab />))
    pressFind()
    const field = input()
    fireEvent.compositionStart(field)
    fireEvent.change(field, { target: { value: "huan" } })
    fireEvent.keyDown(field, { key: "Enter", keyCode: 229 })
    fireEvent.keyDown(field, { key: "Escape", keyCode: 229 })
    await rest()
    expect(bar()).not.toBeNull()
    expect(find).not.toHaveBeenCalled()

    fireEvent.change(field, { target: { value: "缓存" } })
    fireEvent.compositionEnd(field)
    // WebKit reports the Enter that took the word after the composition.
    fireEvent.keyDown(field, { key: "Enter", keyCode: 229 })
    expect(find).not.toHaveBeenCalled()
    await rest()
    expect(find.mock.calls).toEqual([[CID, "缓存", null]])
    expect(wentTo()).toEqual([THIRD.place])
  })
})

describe("while the conversation goes on", () => {
  it("looks again when a turn has ended, not as it runs", async () => {
    seedRunning()
    render(page(<Tab />))
    pressFind()
    await look("cache")
    fireEvent.click(button("Next match"))
    expect(find.mock.calls).toEqual([[CID, "cache", FIXTURE_CONNECTION]])

    for (const text of ["So far", "So far so", "So far so good"]) {
      act(() =>
        applyFixtureEvents(CID, {
          type: "item.upsert",
          item: replyItem("a2", "t2", text),
        })
      )
      await rest()
    }
    expect(find).toHaveBeenCalledTimes(1)

    find.mockResolvedValue([FIRST, SECOND, THIRD, match("a2", 1)])
    act(() => applyFixtureEvents(CID, ...completeTurnEvents("t2", "a2")))
    await rest()
    expect(find).toHaveBeenCalledTimes(2)
    expect(status()).toBe("1 / 4")
    expect(wentTo()).toEqual([THIRD.place, FIRST.place])
  })

  it("looks again in the transcript that takes the place", async () => {
    const snapshot = {
      seq: 1,
      turns: [{ turn_id: "t1", attempt: 1, stop_reason: "end_turn" as const }],
      items: [userItem("u1", "t1", "Question u1")],
      session: {},
    }
    seedRuntimeSessions(
      runtimeSession(CID, {
        transcript: transcriptFromSnapshot(snapshot, null),
      })
    )
    render(page(<Tab />))
    pressFind()
    await look("cache")
    act(() =>
      useConversationRuntimeStore
        .getState()
        .actions.setTranscript(
          CID,
          transcriptFromSnapshot(snapshot, FIXTURE_CONNECTION)
        )
    )
    await rest()
    expect(find.mock.calls).toEqual([
      [CID, "cache", null],
      [CID, "cache", FIXTURE_CONNECTION],
    ])
    expect(wentTo()).toEqual([THIRD.place])
  })
})

describe("leaving the conversation", () => {
  it("closes it, and it stays closed on the way back", async () => {
    const { rerender } = render(page(<Tab />))
    pressFind()
    await look("cache")
    rerender(page(<Tab active={false} shown={false} />))
    expect(bar()).toBeNull()
    expect(pressFind()).toBe(true)

    rerender(page(<Tab />))
    expect(bar()).toBeNull()
    pressFind()
    expect((input() as HTMLInputElement).value).toBe("")
    expect(status()).toBe("")
  })

  it("is closed in another conversation shown in its place", async () => {
    const { rerender } = render(page(<Tab />))
    pressFind()
    await look("cache")
    rerender(page(<Tab id={OTHER} />))
    expect(bar()).toBeNull()
  })
})
