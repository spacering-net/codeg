"use client"

import { useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { SettingsError } from "@/components/shared/settings-section"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"

import { useSaveState } from "./save-row"

/**
 * The way out of a dialog with a form: `leave` closes it, after a question
 * when something was changed in it. Every way of closing goes through it; the
 * question is rendered beside the dialog's content.
 */
export function useLeave(
  changed: boolean,
  onClose: () => void
): { leave: () => void; question: ReactNode } {
  const t = useTranslations("AcpAgentSettings")
  const [asking, setAsking] = useState(false)
  return {
    leave: () => (changed ? setAsking(true) : onClose()),
    question: asking ? (
      <ConfirmDialog
        title={t("leave.title")}
        description={t("leave.description")}
        confirm={t("leave.discard")}
        cancel={t("leave.stay")}
        destructive
        onConfirm={onClose}
        onClose={() => setAsking(false)}
      />
    ) : null,
  }
}

/** The question before something that isn't undone by itself; mounted while
 *  it is asked. It closes once the work is done, and stays with the reason
 *  when that failed. */
export function ConfirmDialog({
  title,
  description,
  confirm,
  cancel,
  destructive = false,
  onConfirm,
  onClose,
}: {
  title: string
  description: ReactNode
  confirm: string
  /** "Cancel" unless staying has a word of its own. */
  cancel?: string
  destructive?: boolean
  onConfirm: () => Promise<void> | void
  onClose: () => void
}) {
  const t = useTranslations("AcpAgentSettings")
  const { saving, error, run } = useSaveState()
  return (
    <AlertDialog
      open
      onOpenChange={(open) => {
        if (!open && !saving) onClose()
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        {error ? <SettingsError>{error}</SettingsError> : null}
        <AlertDialogFooter>
          <AlertDialogCancel disabled={saving}>
            {cancel ?? t("actions.cancel")}
          </AlertDialogCancel>
          <AlertDialogAction
            variant={destructive ? "destructive" : "default"}
            disabled={saving}
            onClick={(event) => {
              // It closes once the work is done.
              event.preventDefault()
              void run(async () => {
                await onConfirm()
              }).then((done) => {
                if (done) onClose()
              })
            }}
          >
            {saving ? (
              <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
            ) : null}
            {confirm}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
