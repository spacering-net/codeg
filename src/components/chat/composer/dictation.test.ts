import { Editor } from "@tiptap/core"
import { NodeSelection, TextSelection } from "@tiptap/pm/state"
import StarterKit from "@tiptap/starter-kit"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { beginDictation } from "./dictation"
import { buildComposerExtensions } from "./editor-config"
import { textToSeededDoc } from "./plain-text-content"
import { serializeDocToText } from "./to-prompt-blocks"

const BADGE = "[a.ts](file:///a.ts)"

describe("beginDictation", () => {
  let editor: Editor

  beforeEach(() => {
    editor = new Editor({ extensions: buildComposerExtensions() })
  })

  afterEach(() => {
    vi.useRealTimers()
    editor.destroy()
  })

  const text = () => serializeDocToText(editor.state.doc)
  const setText = (value: string) =>
    editor.commands.setContent(textToSeededDoc(value))
  /** In a one-paragraph document, the position after `n` characters is `n + 1`. */
  const select = (from: number, to = from) =>
    editor.view.dispatch(
      editor.state.tr.setSelection(
        TextSelection.create(editor.state.doc, from, to)
      )
    )
  const type = (value: string) =>
    editor.view.dispatch(editor.state.tr.insertText(value))
  const selected = () => {
    const { from, to } = editor.state.selection
    return [from, to]
  }

  describe("the place", () => {
    it("is the caret, which ends up after the text", async () => {
      setText("ab cd")
      select(3)
      expect(await beginDictation(editor).insert("x")).toBe(true)
      expect(text()).toBe("ab x cd")
      expect(selected()).toEqual([5, 5])
    })

    it("follows edits elsewhere and leaves the caret there", async () => {
      setText("hello world")
      select(12)
      const anchor = beginDictation(editor)
      select(1)
      type("oh ")
      await anchor.insert("again")
      expect(text()).toBe("oh hello world again")
      expect(selected()).toEqual([4, 4])
    })

    it("stays after what is typed right there", async () => {
      setText("a")
      select(2)
      const anchor = beginDictation(editor)
      type("b")
      await anchor.insert("c")
      expect(text()).toBe("ab c")
    })

    it("takes a second text after the first", async () => {
      setText("a")
      select(2)
      const anchor = beginDictation(editor)
      await anchor.insert("b")
      await anchor.insert("c")
      expect(text()).toBe("a b c")
    })

    it("falls back to the end when the document is replaced", async () => {
      setText("hello world")
      select(3)
      const anchor = beginDictation(editor)
      setText("new draft")
      await anchor.insert("x")
      expect(text()).toBe("new draft x")
    })

    it("survives clearing the document", async () => {
      setText("hello world")
      select(1, 6)
      const anchor = beginDictation(editor)
      editor.commands.clearContent()
      await anchor.insert("x")
      expect(text()).toBe("x")
    })

    it("does not stretch a selection that ends there", async () => {
      setText("one two")
      select(8)
      const anchor = beginDictation(editor)
      select(5, 8)
      await anchor.insert("x")
      expect(text()).toBe("one two x")
      expect(selected()).toEqual([5, 8])
    })
  })

  describe("a selection", () => {
    it("is replaced", async () => {
      setText("say hello now")
      select(5, 10)
      await beginDictation(editor).insert("goodbye")
      expect(text()).toBe("say goodbye now")
      expect(selected()).toEqual([12, 12])
    })

    it("is kept when the text comes from elsewhere", async () => {
      setText("say hello now")
      select(5, 10)
      await beginDictation(editor, true).insert("goodbye")
      expect(text()).toBe("say hello goodbye now")
    })

    it("is replaced when the caret has moved away", async () => {
      setText("say hello now")
      select(5, 10)
      const anchor = beginDictation(editor)
      select(1)
      await anchor.insert("goodbye")
      expect(text()).toBe("say goodbye now")
      expect(selected()).toEqual([1, 1])
    })

    it("is replaced across paragraphs, which join", async () => {
      editor.commands.setContent({
        type: "doc",
        content: ["one two", "three four"].map((line) => ({
          type: "paragraph",
          content: [{ type: "text", text: line }],
        })),
      })
      select(5, 16)
      await beginDictation(editor).insert("and")
      expect(text()).toBe("one and four")
      expect(editor.state.doc.childCount).toBe(1)
      // After the space it brought along.
      expect(selected()).toEqual([9, 9])
    })

    it("keeps what was typed over it", async () => {
      setText("say hello now")
      select(5, 10)
      const anchor = beginDictation(editor)
      type("bye")
      await anchor.insert("all")
      expect(text()).toBe("say bye all now")
    })

    it("keeps the rest once part of it was deleted", async () => {
      setText("say hello now")
      select(5, 10)
      const anchor = beginDictation(editor)
      select(5, 7)
      editor.commands.deleteSelection()
      await anchor.insert("x")
      expect(text()).toBe("say llo x now")
    })

    it("of the whole draft is kept, and the text goes after it", async () => {
      for (const selectAll of [
        () => select(1, 8),
        () => editor.commands.selectAll(),
      ]) {
        setText("keep me")
        selectAll()
        await beginDictation(editor).insert("too")
        expect(text()).toBe("keep me too")
        expect(selected()).toEqual([12, 12])
      }
    })

    it("of a clicked badge is kept, and the text goes after it", async () => {
      setText(`see ${BADGE} ok`)
      editor.view.dispatch(
        editor.state.tr.setSelection(NodeSelection.create(editor.state.doc, 5))
      )
      await beginDictation(editor).insert("now")
      expect(text()).toBe(`see ${BADGE} now ok`)
      expect(selected()).toEqual([10, 10])
    })

    it("of text that holds a badge is replaced with it", async () => {
      setText(`see ${BADGE} ok`)
      select(5, 6)
      await beginDictation(editor).insert("now")
      expect(text()).toBe("see now ok")
    })
  })

  describe("the text", () => {
    it("breaks lines the way the composer does", async () => {
      setText("x")
      select(2)
      await beginDictation(editor).insert("a\r\nb\n\nc")
      expect(text()).toBe("x a\nb\n\nc")
      expect(editor.getJSON()).toEqual(
        editor.schema.nodeFromJSON(textToSeededDoc("x a\nb\n\nc")).toJSON()
      )
    })

    it("stays literal, never a badge", async () => {
      await beginDictation(editor).insert(`/review ${BADGE}`)
      expect(text()).toBe(`/review ${BADGE}`)
      expect(JSON.stringify(editor.getJSON())).not.toContain("reference")
    })

    it("keeps newlines as characters in a code block", async () => {
      const code = new Editor({
        extensions: [StarterKit],
        content: {
          type: "doc",
          content: [
            { type: "codeBlock", content: [{ type: "text", text: "a" }] },
          ],
        },
      })
      try {
        code.view.dispatch(
          code.state.tr.setSelection(TextSelection.create(code.state.doc, 1))
        )
        await beginDictation(code).insert("x\ny\n")
        expect(code.state.doc.firstChild?.textContent).toBe("x\ny\na")
        expect(code.state.doc.firstChild?.childCount).toBe(1)
      } finally {
        code.destroy()
      }
    })

    it("changes nothing when empty", async () => {
      setText("say hello now")
      select(5, 10)
      expect(await beginDictation(editor).insert("")).toBe(true)
      expect(text()).toBe("say hello now")
    })
  })

  describe("spaces", () => {
    it.each([
      ["hello", "world", "", "hello world"],
      ["", "hi", "there", "hi there"],
      ["a ", "b", " c", "a b c"],
      ["a\n", "b", "\nc", "a\nb\nc"],
      ["안녕", "세상", "이야", "안녕 세상 이야"],
      ["你好", "世界", "啊", "你好世界啊"],
      ["こんにちは。", "カー", "です", "こんにちは。カーです"],
      ["用", "React", "写", "用React写"],
      ["Hello.", "Next", "", "Hello. Next"],
      ["done", "ok", ", then", "done ok, then"],
      ["(", "x", ")", "(x)"],
      ["src/", "main", "", "src/main"],
      ["👍", "thanks", "", "👍 thanks"],
      ["你好", "，", "world", "你好，world"],
    ])("%j + %j + %j", async (before, dictated, after, expected) => {
      setText(before + after)
      select(1 + before.length)
      await beginDictation(editor).insert(dictated)
      expect(text()).toBe(expected)
    })

    it("sets a badge apart in any language, but not from punctuation", async () => {
      setText(BADGE)
      select(2)
      await beginDictation(editor).insert("修复")
      expect(text()).toBe(`${BADGE} 修复`)

      setText(BADGE)
      select(1)
      await beginDictation(editor).insert("修复")
      expect(text()).toBe(`修复 ${BADGE}`)

      setText(BADGE)
      select(2)
      await beginDictation(editor).insert("，修复")
      expect(text()).toBe(`${BADGE}，修复`)
    })
  })

  it("is one step to undo, apart from the typing around it", async () => {
    type("one")
    await beginDictation(editor).insert("two")
    type("x")
    expect(text()).toBe("one twox")
    editor.commands.undo()
    expect(text()).toBe("one two")
    editor.commands.undo()
    expect(text()).toBe("one")
    editor.commands.undo()
    expect(text()).toBe("")
  })

  it("brings a replaced selection back with one undo", async () => {
    setText("say hello now")
    select(5, 10)
    await beginDictation(editor).insert("two\nlines")
    editor.commands.undo()
    expect(text()).toBe("say hello now")
    expect(selected()).toEqual([5, 10])
  })

  it("works in a read-only editor", async () => {
    setText("a")
    select(2)
    const anchor = beginDictation(editor)
    editor.setEditable(false)
    expect(await anchor.insert("b")).toBe(true)
    expect(text()).toBe("a b")
  })

  it("leaves the focus where it is", async () => {
    const host = document.createElement("div")
    const other = document.createElement("input")
    document.body.append(host, other)
    const mounted = new Editor({
      element: host,
      extensions: buildComposerExtensions(),
    })
    try {
      const focus = vi.spyOn(mounted.view, "focus")
      other.focus()
      await beginDictation(mounted).insert("a")
      expect(serializeDocToText(mounted.state.doc)).toBe("a")
      expect(focus).not.toHaveBeenCalled()
      expect(document.activeElement).toBe(other)
    } finally {
      mounted.destroy()
      host.remove()
      other.remove()
    }
  })

  describe("while an input method is composing", () => {
    let composing: boolean

    beforeEach(() => {
      composing = true
      setText("a")
      select(2)
      Object.defineProperty(editor.view, "composing", {
        configurable: true,
        get: () => composing,
      })
      vi.useFakeTimers()
    })

    it("waits for it to end", async () => {
      const done = beginDictation(editor).insert("b")
      await vi.advanceTimersByTimeAsync(1000)
      expect(text()).toBe("a")
      composing = false
      await vi.advanceTimersByTimeAsync(200)
      expect(await done).toBe(true)
      expect(text()).toBe("a b")
    })

    it("gives up when the editor goes away", async () => {
      const done = beginDictation(editor).insert("b")
      await vi.advanceTimersByTimeAsync(100)
      editor.destroy()
      await vi.advanceTimersByTimeAsync(100)
      expect(await done).toBe(false)
    })

    it("gives up when it never ends, and can be asked again", async () => {
      const anchor = beginDictation(editor)
      const done = anchor.insert("b")
      await vi.advanceTimersByTimeAsync(31_000)
      expect(await done).toBe(false)
      expect(text()).toBe("a")
      composing = false
      expect(await anchor.insert("b")).toBe(true)
      expect(text()).toBe("a b")
    })

    it("does not wait for one a read-only editor cut short", async () => {
      editor.setEditable(false)
      expect(await beginDictation(editor).insert("b")).toBe(true)
      expect(text()).toBe("a b")
    })
  })

  it("inserts nothing once released or destroyed", async () => {
    const released = beginDictation(editor)
    const orphan = beginDictation(editor)
    released.release()
    expect(await released.insert("x")).toBe(false)
    expect(text()).toBe("")
    editor.destroy()
    expect(await orphan.insert("x")).toBe(false)
    expect(orphan.context()).toEqual({ before: "", after: "" })
  })

  describe("context", () => {
    it("is the text on both sides, without the selected part", () => {
      setText(`see ${BADGE} old\nend`)
      select(7, 10)
      expect(beginDictation(editor).context()).toEqual({
        before: `see ${BADGE} `,
        after: "\nend",
      })
    })

    it("holds 500 characters a side and no half of a pair", () => {
      setText("a".repeat(600) + "b".repeat(600))
      select(601)
      expect(beginDictation(editor).context()).toEqual({
        before: "a".repeat(500),
        after: "b".repeat(500),
      })

      setText(`${"😀".repeat(300)}b`)
      select(602)
      expect(beginDictation(editor).context().before).toBe(
        `${"😀".repeat(249)}b`
      )
    })
  })
})
