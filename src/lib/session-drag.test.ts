import { describe, it, expect, beforeEach, afterEach, vi } from "vitest"
import {
  SESSION_DROP_COMPOSER_ATTR,
  beginSessionDrag,
  getSessionDropTarget,
  registerSessionDropComposer,
  resetSessionDragForTests,
  sessionDragSourceRef,
  subscribeSessionDropTarget,
} from "./session-drag"
import { resetDragSelectionGuardForTests } from "./drag-selection-guard"
import type { DbConversationSummary } from "./types"

const transportListeners = vi.hoisted(() => new Set<() => void>())
vi.mock("./transport", () => ({
  onActiveTransportChange: (listener: () => void) => {
    transportListeners.add(listener)
    return () => transportListeners.delete(listener)
  },
}))

const conversation = {
  id: 42,
  title: "Refactor the parser",
  agent_type: "claude",
} as unknown as DbConversationSummary

/** Stands in for the composer root the drag hit-tests against. */
function makeComposer(): HTMLElement {
  const el = document.createElement("div")
  el.setAttribute(SESSION_DROP_COMPOSER_ATTR, "")
  document.body.appendChild(el)
  return el
}

/** jsdom has no hit-testing of its own, so `elementFromPoint` is scripted. */
function hits(el: Element | null) {
  return vi.spyOn(document, "elementFromPoint").mockReturnValue(el as Element)
}

const press = (over: Partial<Record<string, number>> = {}) => ({
  button: 0,
  pointerId: 1,
  clientX: 100,
  clientY: 100,
  ...over,
})

function pointer(
  type: string,
  x: number,
  y: number,
  pointerId = 1,
  buttons: number | undefined = undefined
) {
  const event = new Event(type, { bubbles: true }) as PointerEvent
  Object.defineProperties(event, {
    pointerId: { value: pointerId },
    clientX: { value: x },
    clientY: { value: y },
    buttons: { value: buttons },
  })
  window.dispatchEvent(event)
}

describe("session drag", () => {
  beforeEach(() => {
    resetSessionDragForTests()
    resetDragSelectionGuardForTests()
    document.body.innerHTML = ""
  })

  afterEach(() => {
    resetSessionDragForTests()
    resetDragSelectionGuardForTests()
    vi.restoreAllMocks()
  })

  it("does not claim the gesture until the pointer passes the threshold", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    // A press-and-release in place is a click: the row's own handler keeps it.
    pointer("pointerup", 100, 100)

    expect(insert).not.toHaveBeenCalled()
    expect(getSessionDropTarget()).toBeNull()
  })

  it("starts past the threshold and marks the hovered composer", () => {
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert: vi.fn() })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 120, 140)

    expect(getSessionDropTarget()).toBe(composer)
    // The guard is on for the span of the drag.
    expect(document.body.classList.contains("select-none")).toBe(true)
  })

  it("inserts into the composer under the release point", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    pointer("pointerup", 305, 402)

    expect(insert).toHaveBeenCalledTimes(1)
    expect(insert).toHaveBeenCalledWith(conversation, {
      clientX: 305,
      clientY: 402,
      element: composer,
    })
    expect(document.body.classList.contains("select-none")).toBe(false)
    expect(getSessionDropTarget()).toBeNull()
  })

  it("treats a release anywhere but a composer as a cancel", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(document.body)

    const onSettled = vi.fn()
    beginSessionDrag({
      conversation,
      press: press(),
      label: "Refactor",
      onSettled,
    })
    pointer("pointermove", 300, 400)
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(onSettled).toHaveBeenCalledWith("cancelled")
  })

  it("cancels on Escape and restores the guard", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }))
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(document.body.classList.contains("select-none")).toBe(false)
  })

  it("blocks the click from a delayed release after Escape and keeps the next click", async () => {
    const row = document.body.appendChild(document.createElement("button"))
    const open = vi.fn()
    row.addEventListener("click", open)
    const click = (detail: number) =>
      row.dispatchEvent(new MouseEvent("click", { bubbles: true, detail }))
    hits(null)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }))
    await new Promise((resolve) => requestAnimationFrame(resolve))

    // A keyboard-generated click does not consume protection for the pointer.
    click(0)
    pointer("pointerup", 100, 100)
    click(1)
    expect(open).toHaveBeenCalledTimes(1)

    pointer("pointerdown", 100, 100)
    pointer("pointerup", 100, 100)
    click(1)
    expect(open).toHaveBeenCalledTimes(2)
  })

  it("keeps the original text selection when a drag is cancelled", () => {
    const text = document.body.appendChild(
      document.createTextNode("draft text")
    )
    const selection = window.getSelection()!
    selection.setBaseAndExtent(text, 8, text, 2)
    hits(null)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }))
    pointer("pointerup", 300, 400)

    expect(selection.toString()).toBe("aft te")
    expect(selection.anchorOffset).toBe(8)
    expect(selection.focusOffset).toBe(2)
  })

  it("blocks the dblclick event if the second press ended as a drag", () => {
    const row = document.body.appendChild(document.createElement("button"))
    const pinned = vi.fn()
    row.addEventListener("dblclick", pinned)
    hits(row)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    pointer("pointerup", 100, 100)
    row.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 2 }))
    row.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, detail: 2 }))

    expect(pinned).not.toHaveBeenCalled()
  })

  it("cancels on pointercancel (the OS took the pointer away)", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    pointer("pointercancel", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(getSessionDropTarget()).toBeNull()
  })

  it("cancels when the window blurs mid-drag (no pointerup is coming)", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    window.dispatchEvent(new Event("blur"))
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(document.body.classList.contains("select-none")).toBe(false)
  })

  it("cancels when a move reports no button held (released off-window)", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    // The release happened over another window; all we see is a buttonless move.
    pointer("pointermove", 320, 420, 1, 0)
    pointer("pointerup", 320, 420)

    expect(insert).not.toHaveBeenCalled()
    expect(getSessionDropTarget()).toBeNull()
  })

  it("ignores a touch press so finger-scrolling the sidebar never drags", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({
      conversation,
      press: { ...press(), pointerType: "touch" },
      label: "Refactor",
    })
    pointer("pointermove", 300, 400)
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(getSessionDropTarget()).toBeNull()
  })

  it("only takes the left button, and never two gestures at once", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({
      conversation,
      press: press({ button: 2 }),
      label: "Refactor",
    })
    pointer("pointermove", 300, 400)
    pointer("pointerup", 300, 400)
    expect(insert).not.toHaveBeenCalled()

    // A second begin while the first is live is ignored: the first still owns the
    // pointer, so only its own events move or finish the drag.
    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    beginSessionDrag({
      conversation,
      press: press({ pointerId: 2 }),
      label: "Other",
    })
    pointer("pointermove", 300, 400, 1)
    expect(getSessionDropTarget()).toBe(composer)
  })

  it("ignores pointer events from another pointer id", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400, 99)
    expect(getSessionDropTarget()).toBeNull()

    pointer("pointermove", 300, 400, 1)
    expect(getSessionDropTarget()).toBe(composer)
  })

  it("stops routing to a composer that unregistered mid-drag", () => {
    const insert = vi.fn()
    const composer = makeComposer()
    const unregister = registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    unregister()
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
  })

  it("cancels if the hovered composer unmounts and another replaces it", () => {
    const first = makeComposer()
    const replacement = makeComposer()
    const unregister = registerSessionDropComposer(first, { insert: vi.fn() })
    const insert = vi.fn()
    registerSessionDropComposer(replacement, { insert })
    const hit = hits(first)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    unregister()
    first.remove()
    hit.mockReturnValue(replacement)
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(getSessionDropTarget()).toBeNull()
  })

  it("still accepts a different release target while the first is alive", () => {
    const first = makeComposer()
    const second = makeComposer()
    const firstInsert = vi.fn()
    const secondInsert = vi.fn()
    registerSessionDropComposer(first, { insert: firstInsert })
    registerSessionDropComposer(second, { insert: secondInsert })
    const hit = hits(first)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    hit.mockReturnValue(second)
    pointer("pointerup", 500, 400)

    expect(firstInsert).not.toHaveBeenCalled()
    expect(secondInsert).toHaveBeenCalledTimes(1)
  })

  it("does not drop from a source removed by the virtual list", () => {
    const source = document.body.appendChild(document.createElement("span"))
    const composer = makeComposer()
    const insert = vi.fn()
    registerSessionDropComposer(composer, { insert })
    hits(composer)
    const sourcePress = { ...press(), currentTarget: source }

    beginSessionDrag({ conversation, press: sourcePress, label: "Refactor" })
    pointer("pointermove", 300, 400)
    source.remove()
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(document.body.classList.contains("select-none")).toBe(false)
  })

  it("clears the preview and hint as soon as the drag source unmounts", () => {
    const source = document.body.appendChild(document.createElement("span"))
    const unmount = sessionDragSourceRef(source)
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert: vi.fn() })
    hits(composer)

    beginSessionDrag({
      conversation,
      press: { ...press(), currentTarget: source },
      label: "Refactor",
    })
    pointer("pointermove", 300, 400)
    expect(getSessionDropTarget()).toBe(composer)
    unmount?.()
    source.remove()

    expect(getSessionDropTarget()).toBeNull()
    expect(document.body.textContent).not.toContain("Refactor")
  })

  it("cancels a drag when the active service connection changes", () => {
    const composer = makeComposer()
    const insert = vi.fn()
    registerSessionDropComposer(composer, { insert })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    for (const listener of transportListeners) listener()
    pointer("pointerup", 300, 400)

    expect(insert).not.toHaveBeenCalled()
    expect(getSessionDropTarget()).toBeNull()
    expect(transportListeners.size).toBe(0)
  })

  it("keeps a re-registration's handler when the old one unregisters", () => {
    const first = vi.fn()
    const second = vi.fn()
    const composer = makeComposer()
    const unregisterFirst = registerSessionDropComposer(composer, {
      insert: first,
    })
    registerSessionDropComposer(composer, { insert: second })
    hits(composer)

    // A re-render installs `second`; the cleanup that follows must not clear it.
    unregisterFirst()
    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    pointer("pointerup", 300, 400)

    expect(second).toHaveBeenCalledTimes(1)
    expect(first).not.toHaveBeenCalled()
  })

  it("notifies target subscribers once per change, not per move", () => {
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert: vi.fn() })
    hits(composer)
    const listener = vi.fn()
    const unsubscribe = subscribeSessionDropTarget(listener)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 200, 200)
    pointer("pointermove", 210, 210)
    pointer("pointermove", 220, 220)
    expect(listener).toHaveBeenCalledTimes(1)

    unsubscribe()
    pointer("pointerup", 220, 220)
  })

  it("removes the floating preview on release", () => {
    const composer = makeComposer()
    registerSessionDropComposer(composer, { insert: vi.fn() })
    hits(composer)

    beginSessionDrag({ conversation, press: press(), label: "Refactor" })
    pointer("pointermove", 300, 400)
    expect(document.body.textContent).toContain("Refactor")

    pointer("pointerup", 300, 400)
    expect(document.body.textContent).not.toContain("Refactor")
  })
})
