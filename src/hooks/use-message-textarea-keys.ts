"use client"

import type { KeyboardEvent } from "react"

import { decideComposerKey } from "@/components/chat/composer/submit-key"
import { useImeGuard, type ImeGuard } from "@/hooks/use-ime-guard"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"

/**
 * Put a line break at the caret of a controlled `<textarea>`, as if typed:
 * `execCommand` keeps it on the browser's undo stack. Either way an `input`
 * event follows, which is what hands the new value to React's `onChange`.
 */
function insertLineBreak(el: HTMLTextAreaElement): void {
  if (document.execCommand?.("insertText", false, "\n")) return
  el.setRangeText("\n", el.selectionStart, el.selectionEnd, "end")
  el.dispatchEvent(new Event("input", { bubbles: true }))
}

/**
 * The composer's keyboard for a plain `<textarea>` that sends a message: the
 * user's `send_message` / `newline_in_message` shortcuts, decided by the same
 * {@link decideComposerKey}, and never while an IME is composing. Spread the
 * result onto the textarea.
 */
export function useMessageTextareaKeys({
  onSubmit,
  onEscape,
}: {
  onSubmit: () => void
  onEscape?: () => void
}): ImeGuard["props"] & {
  onKeyDown: (event: KeyboardEvent<HTMLTextAreaElement>) => void
} {
  const ime = useImeGuard()
  const { shortcuts } = useShortcutSettings()
  return {
    ...ime.props,
    onKeyDown: (event) => {
      if (ime.isComposing(event)) return
      if (onEscape && event.key === "Escape") {
        event.preventDefault()
        onEscape()
        return
      }
      const action = decideComposerKey(
        {
          key: event.key,
          shiftKey: event.shiftKey,
          altKey: event.altKey,
          ctrlKey: event.ctrlKey,
          metaKey: event.metaKey,
          isComposing: event.nativeEvent.isComposing,
          keyCode: event.keyCode,
        },
        { composing: false, inCodeBlock: false, inList: false },
        {
          submit: shortcuts.send_message,
          newline: shortcuts.newline_in_message,
        }
      )
      if (action === "submit") {
        event.preventDefault()
        onSubmit()
      } else if (action === "newline") {
        // Not left to the browser: the shortcut may be a key it breaks no line
        // on (Ctrl+Enter, Tab).
        event.preventDefault()
        insertLineBreak(event.currentTarget)
      }
    },
  }
}
