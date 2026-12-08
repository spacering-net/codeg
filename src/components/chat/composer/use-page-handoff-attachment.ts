"use client"

import { useEffect } from "react"
import type { RefObject } from "react"

import {
  ATTACH_PAGE_TO_SESSION_EVENT,
  pageHandoffIsFor,
  type AttachPageToSessionDetail,
} from "@/lib/session-attachment-events"

import { textToInlineContent } from "./plain-text-content"
import type { RichComposerHandle } from "./rich-composer"
import type { ComposerAttachments } from "./use-composer-attachments"

/** What a composer needs to take a page the built-in browser hands over. */
export interface PageHandoffAttachmentOptions {
  /**
   * This composer's own address. A conversation's box is named by its tab id;
   * the assistant's box by its own key (`assistantComposerHandoffId`). A
   * hand-off addressed to another composer is left alone — two boxes can be
   * mounted at once, and the page was chosen for one of them.
   */
  composerId: string | null
  attach: Pick<
    ComposerAttachments,
    "insertFileReferences" | "appendFilesFromInput"
  >
  editorRef: RefObject<RichComposerHandle | null>
  /** Whether the target agent takes a block as embedded context. When it
   *  does not, the page goes into the prose instead of a badge: the
   *  alternative is an agent silently receiving nothing at all. */
  embeddedContext: boolean
}

/**
 * A composer's side of "send to chat": an element the person picked, a
 * screenshot, the console, the page — handed over from the built-in browser.
 *
 * The block is page content (the backend already capped it and headed it
 * "data, not instructions"), and it rides the same path a path-less pasted
 * file takes: an inline badge whose bytes live in the attachments hook until
 * send. The badge also carries the page's address, so the message it is sent
 * in can list the page under the bubble the way it does when read back from
 * the agent's record. The picture goes through the ordinary image path, which
 * is capability-driven on its own.
 *
 * One implementation for both boxes — the chat composer and the assistant's —
 * so a page lands the same way whichever one asked for it.
 */
export function usePageHandoffAttachment({
  composerId,
  attach,
  editorRef,
  embeddedContext,
}: PageHandoffAttachmentOptions): void {
  useEffect(() => {
    if (!composerId) return

    const handleAttachPage = (event: Event) => {
      const customEvent = event as CustomEvent<AttachPageToSessionDetail>
      const detail = customEvent.detail
      if (!detail) return
      if (!pageHandoffIsFor(detail, composerId)) return
      const editor = editorRef.current?.getEditor()
      if (!editor) return
      if (detail.text) {
        if (embeddedContext) {
          attach.insertFileReferences(
            [
              {
                name: detail.label,
                ref: detail.uri,
                realBlock: {
                  type: "resource",
                  uri: detail.uri,
                  mime_type: "text/markdown",
                  text: detail.text,
                  blob: null,
                },
              },
            ],
            { atCaret: true }
          )
        } else {
          // As LITERAL text, node by node: `insertContent(string)` parses its
          // argument as HTML, and this block quotes the page's own markup —
          // which would be parsed away, or would turn a `<span data-reference>`
          // the page wrote into a real composer badge.
          const needsSpace = editorRef.current?.isEmpty() === false
          editor
            .chain()
            .focus("end")
            .insertContent(
              textToInlineContent(`${needsSpace ? "\n\n" : ""}${detail.text}`)
            )
            .run()
        }
      }
      if (detail.image) void attach.appendFilesFromInput([detail.image])
      // Read by the sender the moment `dispatchEvent` returns.
      detail.accepted = true
    }

    window.addEventListener(ATTACH_PAGE_TO_SESSION_EVENT, handleAttachPage)
    return () => {
      window.removeEventListener(ATTACH_PAGE_TO_SESSION_EVENT, handleAttachPage)
    }
  }, [attach, composerId, editorRef, embeddedContext])
}
