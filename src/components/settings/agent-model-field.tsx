"use client"

import { useEffect, useId, useState } from "react"
import { useTranslations } from "next-intl"

import { needsModel } from "@/components/settings/agents/sources/source-models"
import { ProviderField } from "@/components/settings/model-provider-choice"
import {
  ModelIdInputWithFetch,
  useProviderModelsErrorText,
} from "@/components/settings/provider-models"
import type { ProviderModelsState } from "@/hooks/use-provider-models"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

/** The model an agent is given on a provider, and what the provider has. */
export interface NamedModel {
  /** Empty: the agent asks for its own. */
  model: string
  /** The ids known to be there; empty: nobody can tell. */
  ids: string[]
}

/** How long a key is left alone before the service is asked with it. */
const ASK_AFTER_MS = 400

/**
 * The model `kind` runs on where a provider is used for it. One whose own
 * models aren't there can't start without one, so the first there is comes
 * filled in.
 */
export function useAgentModel({
  kind,
  models,
  listed,
  asks,
}: {
  /** `null`: it is for no agent, and nothing is asked. */
  kind: AgentType | null
  models: ProviderModelsState
  /** The ids the provider is kept with. */
  listed: readonly string[]
  /** The service is asked for its models by itself. Not where its address is
   *  being typed: the key would go to whatever is there so far. */
  asks: boolean
}) {
  const id = useId()
  /** `null`: as it comes. */
  const [typed, setTyped] = useState<string | null>(null)

  const { request, list, error, fetchNow } = models
  const asksNow = asks && kind !== null && request !== null && !list && !error
  useEffect(() => {
    if (!asksNow) return
    const timer = setTimeout(() => void fetchNow(), ASK_AFTER_MS)
    return () => clearTimeout(timer)
  }, [asksNow, fetchNow])

  const isNeededOf = (ids: readonly string[]) =>
    kind !== null && needsModel(kind, ids)
  const ids = list ? models.models.map((one) => one.id) : [...listed]
  const isNeeded = isNeededOf(ids)
  /** What it is given without a word of the user's; empty: its own do, or
   *  nobody can tell yet what is there. */
  const usual = isNeeded ? (listed[0] ?? ids[0] ?? "") : ""
  const value = typed ?? usual

  /** What is to be used. Where the service hasn't answered yet, its answer is
   *  waited for. `null`: the user is now shown the model that is needed, or
   *  why nobody can tell; knowing that, they may go on without one. */
  const settle = async (): Promise<NamedModel | null> => {
    const model = value.trim()
    if (kind === null || model || list || error || ids.length > 0) {
      return { model, ids }
    }
    const there = (await fetchNow())?.models.map((one) => one.id)
    if (there && !isNeededOf(there)) return { model, ids: there }
    document.getElementById(id)?.focus()
    return null
  }

  return {
    id,
    kind,
    models,
    value,
    /** `null`: back to what comes by itself. */
    setValue: setTyped,
    isNeeded,
    /** One is needed and none will come by itself: the user emptied the field,
     *  or the service has none, or doesn't say. */
    isMissing:
      isNeeded &&
      !value.trim() &&
      (typed !== null || list !== null || error !== null),
    settle,
  }
}

export function AgentModelField({
  field,
}: {
  field: ReturnType<typeof useAgentModel>
}) {
  const t = useTranslations("SourceSettings.provider")
  const errorText = useProviderModelsErrorText()
  const { id, kind, models, value, setValue, isNeeded } = field
  if (kind === null) return null
  const agent = getAgentLabel(kind)
  return (
    <ProviderField label={t("model")} htmlFor={id}>
      <ModelIdInputWithFetch
        id={id}
        value={value}
        onChange={setValue}
        state={models}
      />
      <p
        className={cn(
          "text-xs leading-5 break-words",
          models.error ? "text-destructive" : "text-muted-foreground"
        )}
      >
        {models.error
          ? errorText(models.error)
          : isNeeded
            ? t("modelNeeded", { agent })
            : t("modelOptional", { agent })}
      </p>
      {models.error ? (
        <p className="text-xs leading-5 text-muted-foreground">
          {isNeeded ? t("modelNeeded", { agent }) : t("modelUnread")}
        </p>
      ) : null}
    </ProviderField>
  )
}
