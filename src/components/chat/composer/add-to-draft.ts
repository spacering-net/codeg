import type { JSONContent } from "@tiptap/core"

import {
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "@/lib/message-input-draft"

import { textToInlineContent, textToSeededDoc } from "./plain-text-content"
import type { ReferenceAttrs } from "./types"

/** Adds a text to a saved draft, as a paragraph of its own; what is there,
 *  badges included, stays. For a composer that is not open: one that is would
 *  save its own content over it. */
export function addToDraft(draftKey: string, text: string): void {
  appendParagraph(draftKey, savedBlocks(draftKey), textToInlineContent(text))
}

/** Adds a badge to a saved draft the same way, unless it has it already. */
export function addReferenceToDraft(
  draftKey: string,
  reference: ReferenceAttrs
): void {
  const before = savedBlocks(draftKey)
  const held = before.some((block) =>
    block.content?.some(
      (node) =>
        node.type === "reference" &&
        node.attrs?.refType === reference.refType &&
        node.attrs.uri === reference.uri
    )
  )
  if (held) return
  appendParagraph(draftKey, before, [
    { type: "reference", attrs: reference },
    { type: "text", text: " " },
  ])
}

function savedBlocks(draftKey: string): JSONContent[] {
  const saved = loadMessageInputDraftV2(draftKey)
  const doc =
    saved?.kind === "legacyMarkdown"
      ? textToSeededDoc(saved.markdown)
      : saved?.doc
  return doc?.content ?? []
}

function appendParagraph(
  draftKey: string,
  before: JSONContent[],
  content: JSONContent[]
): void {
  saveMessageInputDraftV2(draftKey, {
    type: "doc",
    content: [...before, { type: "paragraph", content }],
  })
}
