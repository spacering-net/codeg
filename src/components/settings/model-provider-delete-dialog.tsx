"use client"

import { useCallback, useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  kindsOf,
  useAgentNames,
} from "@/components/settings/model-provider-agents"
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
import { useRead } from "@/hooks/use-read"
import {
  deleteModelProvider,
  getProviderDeleteImpact,
} from "@/lib/api/model-providers"
import { toErrorMessage } from "@/lib/app-error"
import type { ModelProviderInfo } from "@/lib/types"

/** The question before a provider is deleted, with what goes with it. */
export function ModelProviderDeleteDialog({
  provider,
  open,
  onOpenChange,
  onDeleted,
}: {
  provider: ModelProviderInfo | null
  open: boolean
  onOpenChange: (open: boolean) => void
  onDeleted: () => void
}) {
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogContent>
        {provider ? (
          <DeleteQuestion
            key={provider.id}
            provider={provider}
            onClose={() => onOpenChange(false)}
            onDeleted={onDeleted}
          />
        ) : null}
      </AlertDialogContent>
    </AlertDialog>
  )
}

function DeleteQuestion({
  provider,
  onClose,
  onDeleted,
}: {
  provider: ModelProviderInfo
  onClose: () => void
  onDeleted: () => void
}) {
  const t = useTranslations("ModelProviderSettings")
  const tRemove = useTranslations("SourceSettings.remove")
  const names = useAgentNames()
  const { id } = provider
  const {
    value: impact,
    error: unread,
    retry,
  } = useRead(useCallback(() => getProviderDeleteImpact(id), [id]))
  const [failed, setFailed] = useState<string | null>(null)
  const [deleting, setDeleting] = useState(false)
  const error = failed ?? unread
  const fixed = impact?.fixed ?? []
  const last = impact?.last ?? []

  const remove = async () => {
    setDeleting(true)
    setFailed(null)
    try {
      await deleteModelProvider(id)
      toast.success(t("deleteSuccess"))
      onClose()
      onDeleted()
    } catch (e) {
      setFailed(toErrorMessage(e))
      setDeleting(false)
    }
  }

  return (
    <>
      <AlertDialogHeader>
        <AlertDialogTitle>
          {t("deleteTitle", { name: provider.name })}
        </AlertDialogTitle>
        <AlertDialogDescription asChild>
          <div className="space-y-2">
            {impact ? (
              <>
                <p>
                  {impact.sources.length > 0
                    ? t("deleteInUse", {
                        agents: names(kindsOf(impact.sources)),
                        count: impact.conversations,
                      })
                    : t("deleteUnused")}
                </p>
                {fixed.length > 0 ? (
                  <p>
                    {tRemove("fixed", {
                      names: fixed.join(t("listSeparator")),
                    })}
                  </p>
                ) : null}
                {last.length > 0 ? (
                  <p>{t("deleteLast", { agents: names(last) })}</p>
                ) : null}
                {impact.speech ? <p>{t("deleteSpeech")}</p> : null}
              </>
            ) : unread ? null : (
              <p className="flex items-center gap-2">
                <Loader2 className="size-3.5 animate-spin" />
                {t("deleteChecking")}
              </p>
            )}
          </div>
        </AlertDialogDescription>
      </AlertDialogHeader>
      {error ? <SettingsError>{error}</SettingsError> : null}
      <AlertDialogFooter>
        <AlertDialogCancel disabled={deleting}>{t("cancel")}</AlertDialogCancel>
        {unread ? (
          <Button type="button" variant="outline" onClick={retry}>
            {t("retry")}
          </Button>
        ) : null}
        <AlertDialogAction
          variant="destructive"
          // Not before what it takes with it was said.
          disabled={deleting || !impact}
          onClick={(event) => {
            // It closes once it is deleted.
            event.preventDefault()
            void remove()
          }}
        >
          {deleting ? <Loader2 className="size-3.5 animate-spin" /> : null}
          {t("delete")}
        </AlertDialogAction>
      </AlertDialogFooter>
    </>
  )
}
