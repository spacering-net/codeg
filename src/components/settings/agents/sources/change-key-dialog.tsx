"use client"

import { useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import { ModelProviderDialog } from "@/components/settings/model-provider-dialog"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import { getSourceEnv, updateSource } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { findSource } from "@/lib/source-label"
import { useSources } from "@/stores/sources-store"

import { filledIn, KeyFields } from "./key-fields"

export interface ChangeKeyDialogProps {
  /** One whose key is entered in Codeg (`keyIsOurs`). */
  id: AgentInstanceId
  open: boolean
  /** A conversation waits for it, and goes on once it is saved. */
  goesOn?: boolean
  onOpenChange: (open: boolean) => void
  onSaved: () => void
}

/** Another key for a source, where that key is kept: with its provider, for
 *  every agent that uses it, or with the source itself. */
export function ChangeKeyDialog(props: ChangeKeyDialogProps) {
  const { id, open, onOpenChange, onSaved } = props
  const { kinds } = useSources()
  const provider = findSource(kinds, id)?.provider
  if (provider) {
    return (
      <ModelProviderDialog
        provider={provider}
        open={open}
        onOpenChange={onOpenChange}
        onSaved={onSaved}
      />
    )
  }
  const kind = parseAgentInstanceId(id)?.kind
  const variable = kinds?.find((one) => one.kind === kind)?.add.key?.env
  return variable ? <VendorKeyDialog {...props} variable={variable} /> : null
}

function VendorKeyDialog({
  open,
  onOpenChange,
  ...rest
}: ChangeKeyDialogProps & { variable: string }) {
  const [busy, setBusy] = useState(false)
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!busy) onOpenChange(next)
      }}
    >
      <DialogContent className="sm:max-w-lg">
        <VendorKeyForm
          {...rest}
          busy={busy}
          onBusy={setBusy}
          onClose={() => onOpenChange(false)}
        />
      </DialogContent>
    </Dialog>
  )
}

function VendorKeyForm({
  id,
  variable,
  goesOn = false,
  busy,
  onBusy,
  onClose,
  onSaved,
}: Omit<ChangeKeyDialogProps, "open" | "onOpenChange"> & {
  variable: string
  busy: boolean
  onBusy: (busy: boolean) => void
  onClose: () => void
}) {
  const t = useTranslations("StopCard.key")
  const tDetail = useTranslations("SourceSettings.detail")
  const nameOf = useSourceName()
  const [values, setValues] = useState<Record<string, string>>({})
  const [error, setError] = useState<string | null>(null)
  const save = async () => {
    onBusy(true)
    setError(null)
    try {
      // The rest of its variables stay: saving replaces them all.
      const saved = await getSourceEnv(id)
      await updateSource(id, { env: { ...saved, ...filledIn(values) } })
      onSaved()
      onClose()
    } catch (failure) {
      setError(toErrorMessage(failure))
    } finally {
      onBusy(false)
    }
  }
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("title", { name: nameOf(id) })}</DialogTitle>
        {goesOn ? <DialogDescription>{t("hint")}</DialogDescription> : null}
      </DialogHeader>
      <form
        className="contents"
        noValidate
        onSubmit={(event) => {
          event.preventDefault()
          void save()
        }}
      >
        <KeyFields
          form={{ env: variable }}
          values={values}
          disabled={busy}
          autoFocus
          onChange={setValues}
        />
        {error ? <SettingsError>{error}</SettingsError> : null}
        <DialogFooter>
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={onClose}
          >
            {t("cancel")}
          </Button>
          <Button type="submit" disabled={busy || !values[variable]?.trim()}>
            {busy ? <Loader2 className="animate-spin" aria-hidden /> : null}
            {goesOn ? t("save") : tDetail("save")}
          </Button>
        </DialogFooter>
      </form>
    </>
  )
}
