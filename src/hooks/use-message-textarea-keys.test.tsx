import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { useState } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import {
  DEFAULT_SHORTCUTS,
  writeShortcutSettings,
} from "@/lib/keyboard-shortcuts"
import { useMessageTextareaKeys } from "./use-message-textarea-keys"

const onSubmit = vi.fn()
const onEscape = vi.fn()

function Box() {
  const [text, setText] = useState("one two")
  const keys = useMessageTextareaKeys({ onSubmit, onEscape })
  return (
    <textarea
      value={text}
      onChange={(e) => setText(e.target.value)}
      {...keys}
    />
  )
}

/** Render the box with these shortcuts, its " " (between the words) selected. */
function setup(send_message: string, newline_in_message: string) {
  writeShortcutSettings({
    ...DEFAULT_SHORTCUTS,
    send_message,
    newline_in_message,
  })
  render(<Box />)
  const box = screen.getByRole<HTMLTextAreaElement>("textbox")
  box.focus()
  box.setSelectionRange(3, 4)
  return { box, user: userEvent.setup() }
}

beforeEach(() => {
  window.localStorage.clear()
  onSubmit.mockClear()
  onEscape.mockClear()
})
afterEach(cleanup)

describe("useMessageTextareaKeys", () => {
  it("sends on Enter and breaks the line on Shift+Enter by default", async () => {
    const { box, user } = setup("enter", "shift+enter")
    await user.keyboard("{Shift>}{Enter}{/Shift}")
    expect(box).toHaveValue("one\ntwo")
    expect(onSubmit).not.toHaveBeenCalled()
    await user.keyboard("{Enter}")
    expect(onSubmit).toHaveBeenCalledTimes(1)
    expect(box).toHaveValue("one\ntwo")
  })

  it("breaks the line at the caret on a key the browser would not", async () => {
    const { box, user } = setup("enter", "mod+enter")
    await user.keyboard("{Control>}{Enter}{/Control}")
    expect(box).toHaveValue("one\ntwo")
    expect(box.selectionStart).toBe(4)
    expect(box.selectionEnd).toBe(4)
    expect(onSubmit).not.toHaveBeenCalled()
  })

  it("leaves an Enter bound to nothing to the browser", async () => {
    const { box, user } = setup("mod+enter", "shift+enter")
    await user.keyboard("{Enter}")
    expect(box).toHaveValue("one\ntwo")
    expect(onSubmit).not.toHaveBeenCalled()
  })

  it("leaves the keys of an IME composition alone", () => {
    const { box } = setup("enter", "shift+enter")
    fireEvent.keyDown(box, { key: "Enter", keyCode: 229 })
    fireEvent.compositionStart(box)
    fireEvent.keyDown(box, { key: "Enter" })
    fireEvent.keyDown(box, { key: "Escape" })
    expect(onSubmit).not.toHaveBeenCalled()
    expect(onEscape).not.toHaveBeenCalled()

    fireEvent.compositionEnd(box)
    fireEvent.keyDown(box, { key: "Escape" })
    expect(onEscape).toHaveBeenCalledTimes(1)
  })
})
