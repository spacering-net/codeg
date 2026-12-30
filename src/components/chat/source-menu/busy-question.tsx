"use client"

import { useTranslations } from "next-intl"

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

/** Asked before a conversation goes elsewhere while work still runs in its
 *  background, which that would stop. */
export function BusyQuestion({
  asked,
  onStop,
  onCancel,
}: {
  /** Where it goes, and what runs, by name; `null`: nothing to ask. */
  asked: { name: string; tasks: readonly string[] } | null
  onStop: () => void
  onCancel: () => void
}) {
  const t = useTranslations("SourceMenu")
  return (
    <AlertDialog
      open={asked !== null}
      onOpenChange={(open) => {
        if (!open) onCancel()
      }}
    >
      {asked ? (
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("busy.title")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("busy.description", {
                name: asked.name,
                tasks: asked.tasks.join(", "),
              })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("busy.cancel")}</AlertDialogCancel>
            <AlertDialogAction
              onClick={(event) => {
                // It closes with the question, not as a cancel.
                event.preventDefault()
                onStop()
              }}
            >
              {t("busy.stop")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      ) : null}
    </AlertDialog>
  )
}
