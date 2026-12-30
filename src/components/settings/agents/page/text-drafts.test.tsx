import { act, renderHook } from "@testing-library/react"
import { beforeEach, describe, expect, it } from "vitest"

import {
  discardTexts,
  useFormDraft,
  useTextDraft,
  useUnsavedText,
} from "./text-drafts"

beforeEach(() => discardTexts())

function draftOf(stored: string, field = "config") {
  return renderHook(
    (props: { stored: string }) => useTextDraft("gemini", field, props.stored),
    { initialProps: { stored } }
  )
}

describe("useTextDraft", () => {
  it("follows the file while nothing is typed", () => {
    const { result, rerender } = draftOf("one")
    rerender({ stored: "two" })
    expect(result.current).toMatchObject({
      text: "two",
      dirty: false,
      outdated: false,
    })
  })

  it("keeps what is typed when its editor closes, and marks the agent", () => {
    const first = draftOf("one")
    act(() => first.result.current.setText("typed"))
    first.unmount()

    expect(draftOf("one").result.current).toMatchObject({
      text: "typed",
      dirty: true,
    })
    expect(renderHook(() => useUnsavedText("gemini")).result.current).toBe(true)
    expect(renderHook(() => useUnsavedText()).result.current).toBe(true)
    expect(renderHook(() => useUnsavedText("codex")).result.current).toBe(false)
    expect(renderHook(() => useUnsavedText(null)).result.current).toBe(false)
  })

  it("says so when the file changed since the typing began", () => {
    const { result, rerender } = draftOf("one")
    act(() => result.current.setText("typed"))
    expect(result.current.outdated).toBe(false)
    rerender({ stored: "from outside" })
    expect(result.current).toMatchObject({ text: "typed", outdated: true })

    act(() => result.current.discard())
    expect(result.current).toMatchObject({ text: "from outside", dirty: false })
  })

  it("stays until it is said to be saved", () => {
    const { result, rerender } = draftOf("one")
    act(() => result.current.setText("typed"))
    // Shown as if it was stored, which then failed.
    rerender({ stored: "typed" })
    expect(result.current).toMatchObject({ dirty: true, outdated: false })
    rerender({ stored: "one" })
    expect(result.current).toMatchObject({ text: "typed", dirty: true })

    act(() => result.current.saved("typed"))
    expect(renderHook(() => useUnsavedText()).result.current).toBe(false)
    // The next change of the file shows.
    rerender({ stored: "later" })
    expect(result.current.text).toBe("later")
  })

  it("drops a text typed back to what is stored", () => {
    const { result } = draftOf("one")
    act(() => result.current.setText("typed"))
    act(() => result.current.setText("one"))
    expect(renderHook(() => useUnsavedText()).result.current).toBe(false)
  })

  it("keeps what was typed while a save was on its way", () => {
    const { result, rerender } = draftOf("one")
    act(() => result.current.setText("sent"))
    act(() => result.current.setText("sent and more"))
    act(() => result.current.saved("sent"))
    rerender({ stored: "sent" })
    expect(result.current).toMatchObject({
      text: "sent and more",
      dirty: true,
      outdated: false,
    })

    act(() => result.current.saved("sent and more"))
    rerender({ stored: "sent and more" })
    expect(result.current.dirty).toBe(false)
  })

  it("keeps the fields of an agent, and the agents, apart", () => {
    const config = draftOf("one")
    const notes = draftOf("one", "instructions")
    act(() => config.result.current.setText("typed"))
    expect(notes.result.current.text).toBe("one")
    act(() => discardTexts("codex"))
    expect(config.result.current.text).toBe("typed")
    act(() => discardTexts("gemini"))
    expect(config.result.current.text).toBe("one")
  })
})

describe("useFormDraft", () => {
  it("holds several fields as one text", () => {
    const stored = { url: "https://a", model: "m" }
    const { result, rerender } = renderHook(
      (props: { stored: typeof stored }) =>
        useFormDraft("gemini", "form", props.stored),
      { initialProps: { stored } }
    )
    act(() => result.current.change({ model: "n" }))
    expect(result.current.value).toEqual({ url: "https://a", model: "n" })
    expect(result.current.dirty).toBe(true)

    // The same values read again are no change of the file.
    rerender({ stored: { ...stored } })
    expect(result.current.outdated).toBe(false)

    act(() => result.current.saved(result.current.text))
    rerender({ stored: { url: "https://a", model: "n" } })
    expect(result.current.dirty).toBe(false)
  })
})
