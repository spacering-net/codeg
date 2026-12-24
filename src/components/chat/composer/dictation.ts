import type { Editor } from "@tiptap/core"
import { closeHistory } from "@tiptap/pm/history"
import { Fragment, type Node as ProseMirrorNode } from "@tiptap/pm/model"
import {
  NodeSelection,
  Selection,
  TextSelection,
  type Transaction,
} from "@tiptap/pm/state"

import { textToInlineContent } from "./plain-text-content"
import { composerLeafText } from "./to-prompt-blocks"

/** Where a dictated text goes: the selection when it began, following every
 *  edit since. */
export interface DictationAnchor {
  /**
   * Puts the text there as plain text, one step to undo, without taking the
   * focus. Waits while an input method is composing. `false`: the editor is
   * gone, or the composing outlasted the wait — the place still holds then, so
   * the caller may try again.
   */
  insert(text: string): Promise<boolean>
  /** The text around the place, up to 500 characters each. */
  context(): { before: string; after: string }
  release(): void
}

const CONTEXT_CHARS = 500

/** How long an insert waits for an open composition. Generous: a Korean
 *  syllable stays composing until the next key. */
const COMPOSITION_WAIT_MS = 30_000
const COMPOSITION_POLL_MS = 50

/** `keepsSelection`: the text comes from elsewhere, so what is selected here is
 *  not what it replaces. */
export function beginDictation(
  editor: Editor,
  keepsSelection = false
): DictationAnchor {
  const { doc: startDoc, selection } = editor.state
  let { from, to } = selection
  // Selected text is what the dictation replaces, with two exceptions that go
  // after it instead: the whole draft (selected by habit, lost by surprise) and
  // a badge someone clicked, which is not text.
  let replaces =
    !keepsSelection &&
    !selection.empty &&
    !(selection instanceof NodeSelection) &&
    !(
      from <= Selection.atStart(startDoc).from &&
      to >= Selection.atEnd(startDoc).to
    )
  let over = false

  const follow = (tr: Transaction) => {
    for (const map of tr.mapping.maps) {
      // Once the selected text was edited, what stands there is the person's
      // newer text: go after it, delete none of it. Replacing the document
      // (setText, clear) lands here too, and maps to its end.
      map.forEach((start, end) => {
        if (start < to && end > from) replaces = false
      })
      from = map.map(from, 1)
      to = map.map(to, replaces ? -1 : 1)
    }
  }
  const onTransaction = ({
    transaction,
    appendedTransactions,
  }: {
    transaction: Transaction
    appendedTransactions: Transaction[]
  }) => {
    follow(transaction)
    appendedTransactions.forEach(follow)
  }
  const release = () => {
    over = true
    editor.off("transaction", onTransaction)
    editor.off("destroy", release)
  }
  editor.on("transaction", onTransaction)
  editor.on("destroy", release)

  const gone = () => over || editor.isDestroyed

  /** The range the text takes, inside text blocks. */
  const place = (doc: ProseMirrorNode): { from: number; to: number } => {
    if (replaces) return { from, to }
    const $to = doc.resolve(to)
    // After the document was replaced, the position is outside its last block.
    const pos = $to.parent.inlineContent ? to : Selection.near($to, -1).to
    return { from: pos, to: pos }
  }

  const put = (text: string) => {
    const { state } = editor
    const { tr } = state
    const at = place(state.doc)
    const content = inlineContentAt(state.doc, at, text)
    const end = at.from + content.size

    if (at.from < at.to) tr.delete(at.from, at.to)
    tr.insert(at.from, content)

    const { selection: sel } = state
    const selectionIsPlace = sel.empty
      ? sel.from >= at.from && sel.from <= at.to
      : sel.from === from && sel.to === to
    if (selectionIsPlace) {
      tr.setSelection(TextSelection.create(tr.doc, end)).scrollIntoView()
    } else if (sel instanceof TextSelection && !sel.empty) {
      // Text selected elsewhere: ProseMirror's own mapping would stretch a
      // selection ending at the place over the new text.
      const start = tr.mapping.map(sel.from, 1)
      const stop = Math.max(start, tr.mapping.map(sel.to, -1))
      tr.setSelection(
        sel.anchor <= sel.head
          ? TextSelection.create(tr.doc, start, stop)
          : TextSelection.create(tr.doc, stop, start)
      )
    }

    // Closed on both sides, so undo takes the dictated text alone and not the
    // typing right before or after it.
    editor.view.dispatch(closeHistory(tr))
    from = to
    if (!gone()) editor.view.dispatch(closeHistory(editor.state.tr))
  }

  return {
    insert: async (text) => {
      if (!(await compositionEnded(editor, gone))) return false
      const plain = text.replace(/\r\n?/g, "\n")
      if (plain) put(plain)
      return true
    },
    context: () => {
      if (gone()) return { before: "", after: "" }
      const { doc } = editor.state
      const at = place(doc)
      const between = (start: number, stop: number) =>
        doc.textBetween(start, stop, "\n", composerLeafText)
      // A pair cut in half would leave a lone surrogate, which the backend's
      // JSON parser refuses.
      return {
        before: between(0, at.from)
          .slice(-CONTEXT_CHARS)
          .replace(/^[\uDC00-\uDFFF]/, ""),
        after: between(at.to, doc.content.size)
          .slice(0, CONTEXT_CHARS)
          .replace(/[\uD800-\uDBFF]$/, ""),
      }
    },
    release,
  }
}

/**
 * Waits until no input method is composing: text put in meanwhile can break the
 * composition off. `false`: the editor went away, or it took too long.
 *
 * Polled, because ProseMirror also ends a composition without a DOM event (its
 * timeout on Android), and drops the event of one that a read-only editor cut
 * short — hence also the check that the editor is editable.
 */
async function compositionEnded(
  editor: Editor,
  gone: () => boolean
): Promise<boolean> {
  const composing = () => editor.view.editable && editor.view.composing
  const pause = () =>
    new Promise<void>((resolve) => setTimeout(resolve, COMPOSITION_POLL_MS))
  const deadline = Date.now() + COMPOSITION_WAIT_MS

  if (gone()) return false
  while (composing()) {
    while (composing()) {
      if (Date.now() >= deadline) return false
      await pause()
      if (gone()) return false
    }
    // ProseMirror still tidies up for 20 ms after `compositionend`.
    await pause()
    if (gone()) return false
  }
  return true
}

/** The text as the composer holds typed text, spaced from its neighbours. */
function inlineContentAt(
  doc: ProseMirrorNode,
  at: { from: number; to: number },
  text: string
): Fragment {
  const $from = doc.resolve(at.from)
  const $to = doc.resolve(at.to)
  const before = needsSpaceAfter($from.nodeBefore, text) ? " " : ""
  const after = needsSpaceBefore($to.nodeAfter, text) ? " " : ""
  const spaced = before + text + after
  const { schema } = doc.type
  return $from.parent.type.spec.code
    ? Fragment.from(schema.text(spaced))
    : Fragment.fromJSON(schema, textToInlineContent(spaced))
}

/** Characters with no space around them: white space itself, and the scripts
 *  written without spaces, with their punctuation. Hangul is not among them. */
const UNSPACED =
  /[\s\p{Script_Extensions=Han}\p{Script_Extensions=Hiragana}\p{Script_Extensions=Katakana}\p{Script_Extensions=Bopomofo}\uFF00-\uFF60\uFFE0-\uFFEF]/u
/** Punctuation the next word sticks to. */
const STICKS_TO_NEXT = /[\p{Ps}\p{Pi}\p{Pd}\p{Pc}\p{Sc}"'`/\\@#&*+=<>|~^¿¡]/u
/** Punctuation that sticks to the word before it. */
const STICKS_TO_PREVIOUS =
  /[\p{Pe}\p{Pf}\p{Pd}\p{Pc},.!?;:…%"'`/\\\u060C\u061B\u061F]/u

function wantsSpace(left: string, right: string): boolean {
  return (
    !UNSPACED.test(left) &&
    !UNSPACED.test(right) &&
    !STICKS_TO_NEXT.test(left) &&
    !STICKS_TO_PREVIOUS.test(right)
  )
}

/** A badge is a word of its own in any language: `/review修复` would no longer
 *  be the command. */
function besideBadge(char: string): string {
  return /\p{L}/u.test(char) ? "x" : char
}

function needsSpaceAfter(node: ProseMirrorNode | null, text: string): boolean {
  if (!node || node.type.name === "hardBreak") return false
  const char = firstChar(text)
  return node.isText
    ? wantsSpace(lastChar(node.text ?? ""), char)
    : wantsSpace("x", besideBadge(char))
}

function needsSpaceBefore(node: ProseMirrorNode | null, text: string): boolean {
  if (!node || node.type.name === "hardBreak") return false
  const char = lastChar(text)
  return node.isText
    ? wantsSpace(char, firstChar(node.text ?? ""))
    : wantsSpace(besideBadge(char), "x")
}

function firstChar(text: string): string {
  return Array.from(text.slice(0, 2))[0] ?? ""
}

function lastChar(text: string): string {
  return Array.from(text.slice(-2)).pop() ?? ""
}
