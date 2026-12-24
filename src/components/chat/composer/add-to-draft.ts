import {
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "@/lib/message-input-draft"

import { textToInlineContent, textToSeededDoc } from "./plain-text-content"

/** Adds a text to a saved draft, as a paragraph of its own; what is there,
 *  badges included, stays. For a composer that is not open: one that is would
 *  save its own content over it. */
export function addToDraft(draftKey: string, text: string): void {
  const saved = loadMessageInputDraftV2(draftKey)
  const before =
    saved?.kind === "legacyMarkdown"
      ? textToSeededDoc(saved.markdown)
      : saved?.doc
  saveMessageInputDraftV2(draftKey, {
    type: "doc",
    content: [
      ...(before?.content ?? []),
      { type: "paragraph", content: textToInlineContent(text) },
    ],
  })
}
