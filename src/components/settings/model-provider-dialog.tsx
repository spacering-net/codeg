"use client"

import { useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  AutoUseQuestion,
  type AddedSource,
} from "@/components/settings/agents/sources/auto-use-question"
import {
  ProviderAgentsField,
  kindsOf,
  useAddForAgents,
  useProviderAgents,
} from "@/components/settings/model-provider-agents"
import { ModelProviderForm } from "@/components/settings/model-provider-form"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { useRead } from "@/hooks/use-read"
import { listModelProviders } from "@/lib/api/model-providers"
import type { AgentType, ModelProviderInfo } from "@/lib/types"
import { cn } from "@/lib/utils"

interface ModelProviderDialogProps {
  /** `null` adds a provider; a provider edits it, read again as this opens. */
  provider: Pick<ModelProviderInfo, "id"> | null
  open: boolean
  onOpenChange: (open: boolean) => void
  /** It is stored; the agents picked for it may still be on their way. */
  onSaved: (provider: ModelProviderInfo) => void
}

/** Add or edit a model provider, and pick the agents it is used for. */
export function ModelProviderDialog({
  provider,
  open,
  onOpenChange,
  onSaved,
}: ModelProviderDialogProps) {
  const rest = { onClose: () => onOpenChange(false), onSaved }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className={cn(
          "max-h-[90vh] overflow-y-auto sm:max-w-xl",
          // A phone: the whole screen, edge to edge, its top and its footer
          // clear of the notch and the home indicator.
          "max-sm:fixed max-sm:inset-0 max-sm:h-dvh max-sm:max-h-none max-sm:w-auto max-sm:max-w-none max-sm:rounded-none max-sm:ring-0 max-sm:pt-[max(1.5rem,env(safe-area-inset-top))] max-sm:pb-[max(1.5rem,env(safe-area-inset-bottom))]"
        )}
        closeButtonClassName="max-sm:top-[max(1rem,env(safe-area-inset-top))]"
      >
        {provider ? (
          <StoredProvider key={provider.id} id={provider.id} {...rest} />
        ) : (
          <ProviderWithAgents key="new" provider={null} {...rest} />
        )}
      </DialogContent>
    </Dialog>
  )
}

type ContentProps = Pick<ModelProviderDialogProps, "onSaved"> & {
  onClose: () => void
}

/** Edits what is stored now: what a page holds may have been changed in
 *  another window, and saving would put that back. */
function StoredProvider({ id, ...rest }: ContentProps & { id: number }) {
  const t = useTranslations("ModelProviderSettings")
  const { value: providers, error, retry } = useRead(listModelProviders)
  const provider = providers?.find((one) => one.id === id)
  if (provider) return <ProviderWithAgents provider={provider} {...rest} />
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("editProvider")}</DialogTitle>
      </DialogHeader>
      {error ? (
        <SettingsError>{error}</SettingsError>
      ) : providers ? (
        <p className="text-sm text-muted-foreground">{t("providerGone")}</p>
      ) : (
        <p
          role="status"
          className="flex items-center gap-2 text-sm text-muted-foreground"
        >
          <Loader2 aria-hidden className="size-4 animate-spin" />
          {t("loadingProvider")}
        </p>
      )}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={rest.onClose}>
          {t("cancel")}
        </Button>
        {error ? (
          <Button type="button" onClick={retry}>
            {t("retry")}
          </Button>
        ) : null}
      </DialogFooter>
    </>
  )
}

function ProviderWithAgents({
  provider,
  onClose,
  onSaved,
}: ContentProps & { provider: ModelProviderInfo | null }) {
  const t = useTranslations("ModelProviderSettings")
  const agents = useProviderAgents() ?? []
  const addForAgents = useAddForAgents()
  const [picked, setPicked] = useState<AgentType[]>([])
  const [asked, setAsked] = useState<AddedSource[]>([])

  const finish = async (saved: ModelProviderInfo) => {
    onSaved(saved)
    const used = kindsOf(saved.sources)
    const asking = await addForAgents(
      saved,
      agents,
      picked.filter((kind) => !used.includes(kind))
    )
    toast.success(provider ? t("editSuccess") : t("createSuccess"))
    if (asking.length > 0) setAsked(asking)
    else onClose()
  }

  if (asked.length > 0) {
    return <AutoUseQuestion asked={asked} onAnswered={onClose} />
  }
  return (
    <>
      <DialogHeader>
        <DialogTitle>
          {provider ? t("editProvider") : t("addProvider")}
        </DialogTitle>
      </DialogHeader>
      <ModelProviderForm
        provider={provider}
        onSaved={finish}
        onCancel={onClose}
      >
        {(endpoints) => (
          <ProviderAgentsField
            title={t("useFor")}
            agents={agents}
            endpoints={endpoints}
            used={kindsOf(provider?.sources ?? [])}
            picked={picked}
            onChange={setPicked}
          />
        )}
      </ModelProviderForm>
    </>
  )
}
