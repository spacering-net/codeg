"use client"

import { useRef, useState } from "react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Textarea } from "@/components/ui/textarea"

type ClipboardDialog =
  | { kind: "copy"; text: string }
  | { kind: "paste"; text: string; send: (text: string) => boolean }

export function TerminalClipboard({
  getCopyText,
  preparePaste,
  focusTerminal,
}: {
  getCopyText: () => string
  /** The sender resolves false when the PTY it was prepared for is gone. */
  preparePaste: () => ((text: string) => boolean) | null
  focusTerminal: () => void
}) {
  const t = useTranslations("Folder.terminal.clipboard")
  const [dialog, setDialog] = useState<ClipboardDialog | null>(null)
  const fieldRef = useRef<HTMLTextAreaElement>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)
  // Set when the dialog closes on a sent paste: focus goes back to the
  // terminal, where the pasted line waits, not to the Paste button — on a
  // hardware keyboard the Enter meant for the shell would reopen the dialog.
  const pastedRef = useRef(false)

  const openPaste = async () => {
    const send = preparePaste()
    if (!send) return
    const opened = { kind: "paste", text: "", send } as const
    setDialog(opened)
    try {
      // Start the read on the button click for Safari's user-activation check.
      const text = await navigator.clipboard?.readText?.()
      if (text) {
        setDialog((current) =>
          current === opened ? { ...opened, text } : current
        )
      }
    } catch {
      // The native Paste menu in the field also works over HTTP.
    }
  }

  const copyOutput = async () => {
    const field = fieldRef.current
    if (!field?.value) return
    const start = field.selectionStart
    const end = field.selectionEnd
    const text = start === end ? field.value : field.value.slice(start, end)

    if (window.isSecureContext && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(text)
        if (fieldRef.current === field) setDialog(null)
        return
      } catch {
        // Fall back to a selection inside the dialog's focus trap.
      }
    }
    if (fieldRef.current !== field) return
    field.focus({ preventScroll: true })
    field.setSelectionRange(
      start === end ? 0 : start,
      start === end ? field.value.length : end
    )
    try {
      if (document.execCommand?.("copy")) setDialog(null)
    } catch {
      // Keep the selection available for the native Copy menu.
    }
  }

  const copying = dialog?.kind === "copy"
  const title = t(copying ? "copyTitle" : "pasteTitle")

  return (
    <>
      <div className="flex gap-1.5">
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="flex-1 touch-manipulation"
          aria-haspopup="dialog"
          onClick={(event) => {
            triggerRef.current = event.currentTarget
            pastedRef.current = false
            setDialog({ kind: "copy", text: getCopyText() })
          }}
        >
          {t("copy")}
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="flex-1 touch-manipulation"
          aria-haspopup="dialog"
          onClick={(event) => {
            triggerRef.current = event.currentTarget
            pastedRef.current = false
            void openPaste()
          }}
        >
          {t("paste")}
        </Button>
      </div>
      <Dialog
        open={dialog !== null}
        onOpenChange={(open) => !open && setDialog(null)}
      >
        <DialogContent
          className="self-start gap-3 p-4"
          onCloseAutoFocus={(event) => {
            event.preventDefault()
            if (pastedRef.current) {
              pastedRef.current = false
              focusTerminal()
            } else {
              triggerRef.current?.focus({ preventScroll: true })
            }
          }}
        >
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription>
              {t(copying ? "copyHint" : "pasteHint")}
            </DialogDescription>
          </DialogHeader>
          <Textarea
            ref={fieldRef}
            aria-label={title}
            className="h-28 field-sizing-fixed select-text overflow-auto font-mono"
            value={dialog?.text ?? ""}
            readOnly={copying}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => {
              if (dialog?.kind === "paste") {
                setDialog({ ...dialog, text: event.target.value })
              }
            }}
          />
          <DialogFooter>
            <Button
              type="button"
              disabled={!dialog?.text}
              onClick={() => {
                if (dialog?.kind === "copy") void copyOutput()
                else if (dialog?.kind === "paste") {
                  pastedRef.current = dialog.send(dialog.text)
                  setDialog(null)
                }
              }}
            >
              {t(copying ? "copy" : "pasteTitle")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  )
}
