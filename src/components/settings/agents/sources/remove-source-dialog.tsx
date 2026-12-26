"use client"

import { useCallback, useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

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
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { useRead } from "@/hooks/use-read"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { getRemoveImpact, removeSource } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"

import type { SourceItem } from "./source-view"

interface RemoveSourceDialogProps {
  /** The one to remove; kept while the dialog closes. */
  item: SourceItem | null
  agent: string
  /** The agent's own settings leave the list with it. */
  ownToo: boolean
  /** What another source is called. */
  nameOf: (id: AgentInstanceId) => string
  open: boolean
  onOpenChange: (open: boolean) => void
  onRemoved: (id: AgentInstanceId) => void
}

/** The question before a source is removed: what stays, what stops, and
 *  whether its login goes too. */
export function RemoveSourceDialog({
  item,
  open,
  onOpenChange,
  ...question
}: RemoveSourceDialogProps) {
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogContent>
        {item ? (
          <RemoveQuestion
            key={item.source.id}
            {...question}
            item={item}
            onClose={() => onOpenChange(false)}
          />
        ) : null}
      </AlertDialogContent>
    </AlertDialog>
  )
}

function RemoveQuestion({
  item,
  agent,
  ownToo,
  nameOf,
  onClose,
  onRemoved,
}: Omit<RemoveSourceDialogProps, "item" | "open" | "onOpenChange"> & {
  item: SourceItem
  onClose: () => void
}) {
  const t = useTranslations("SourceSettings.remove")
  const tPreview = useTranslations("SourceSettings.preview")
  const { source, name } = item
  const { id } = source
  const {
    value: impact,
    error: unread,
    retry,
  } = useRead(useCallback(() => getRemoveImpact(id), [id]))
  const [signOut, setSignOut] = useState(false)
  const [removing, setRemoving] = useState(false)
  const [failed, setFailed] = useState<string | null>(null)
  const error = failed ?? unread

  const remove = () => {
    setRemoving(true)
    setFailed(null)
    removeSource(id, signOut).then(
      () => {
        onClose()
        onRemoved(id)
      },
      (failure: unknown) => {
        setRemoving(false)
        setFailed(toErrorMessage(failure))
      }
    )
  }

  const listed = (names: readonly string[]) => names.join(tPreview("separator"))
  const sharedBy = impact?.shared_by ?? []
  const fixed = impact?.fixed ?? []
  return (
    <>
      <AlertDialogHeader>
        <AlertDialogTitle>{t("title", { name })}</AlertDialogTitle>
        <AlertDialogDescription asChild>
          <div className="space-y-2">
            {impact ? (
              <>
                {impact.conversations > 0 ? (
                  <p>{t("conversations", { count: impact.conversations })}</p>
                ) : null}
                {ownToo ? <p>{t("ownToo", { agent })}</p> : null}
                {source.in_terminal && !signOut ? (
                  <p>{t("terminalStays")}</p>
                ) : null}
                {source.source_type === "provider" ? (
                  <p>{t("providerStays")}</p>
                ) : null}
                {source.source_type === "built_in" ? (
                  <p>{t("builtInStays", { agent })}</p>
                ) : null}
                {sharedBy.length > 0 ? (
                  <p>
                    {t("sharedBy", { names: listed(sharedBy.map(nameOf)) })}
                  </p>
                ) : null}
                {fixed.length > 0 ? (
                  <p>{t("fixed", { names: listed(fixed) })}</p>
                ) : null}
                {impact.last ? (
                  <p>
                    <b className="font-semibold text-foreground">{t("last")}</b>{" "}
                    {t("lastHint", { agent })}
                  </p>
                ) : null}
              </>
            ) : unread ? null : (
              <p role="status" className="flex items-center gap-2">
                <Loader2 aria-hidden className="size-3.5 animate-spin" />
                {t("checking")}
              </p>
            )}
          </div>
        </AlertDialogDescription>
      </AlertDialogHeader>
      {impact?.can_sign_out ? (
        <label className="flex cursor-pointer items-center gap-2 text-sm">
          <Checkbox
            checked={signOut}
            disabled={removing}
            onCheckedChange={(on) => setSignOut(on === true)}
          />
          {t("signOut")}
        </label>
      ) : null}
      {error ? <SettingsError>{error}</SettingsError> : null}
      <AlertDialogFooter>
        <AlertDialogCancel disabled={removing}>{t("cancel")}</AlertDialogCancel>
        {unread ? (
          <Button type="button" variant="outline" onClick={retry}>
            {t("retry")}
          </Button>
        ) : null}
        <AlertDialogAction
          variant="destructive"
          // Not before it was said what that means.
          disabled={removing || !impact}
          onClick={(event) => {
            // It closes once it is removed.
            event.preventDefault()
            remove()
          }}
        >
          {removing ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("confirm")}
        </AlertDialogAction>
      </AlertDialogFooter>
    </>
  )
}
