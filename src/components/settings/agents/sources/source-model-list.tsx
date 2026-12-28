"use client"

import { useCallback, useEffect, useRef, useState } from "react"
import { Check, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  Command,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { describeAgentOptions } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { isModelConfigOption } from "@/lib/model-config-groups"
import type {
  AgentOptionsSnapshot,
  AgentType,
  SessionConfigSelectOptionInfo,
} from "@/lib/types"

/** The models `snapshot` says can be picked, groups and all. */
function modelsIn(
  snapshot: AgentOptionsSnapshot
): SessionConfigSelectOptionInfo[] {
  const kind = snapshot.config_options.find(isModelConfigOption)?.kind
  if (kind?.type !== "select") return []
  return [...kind.options, ...kind.groups.flatMap((group) => group.options)]
}

export type OfferedModels =
  | { state: "loading" }
  | { state: "read"; models: SessionConfigSelectOptionInfo[] }
  | { state: "failed"; message: string }

/** The models the agent offers on `source`; `null` until `read` asked for
 *  them, which starts the agent there once. */
export function useSourceModels(
  kind: AgentType,
  source: AgentInstanceId
): { offered: OfferedModels | null; read: () => void } {
  const [offered, setOffered] = useState<OfferedModels | null>(null)
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])
  const read = useCallback(() => {
    setOffered({ state: "loading" })
    describeAgentOptions(kind, null, null, source).then(
      (snapshot) => {
        if (mounted.current) {
          setOffered({ state: "read", models: modelsIn(snapshot) })
        }
      },
      (error: unknown) => {
        if (mounted.current) {
          setOffered({ state: "failed", message: toErrorMessage(error) })
        }
      }
    )
  }, [kind, source])
  return { offered, read }
}

/**
 * The models to pick from: the ones read, or an id typed. `noneLabel` adds
 * `null` as a choice of its own.
 */
export function SourceModelList({
  offered,
  value,
  noneLabel,
  onPick,
}: {
  offered: OfferedModels | null
  value: string | null
  noneLabel?: string
  onPick: (model: string | null) => void
}) {
  const t = useTranslations("SourceSettings.model")
  const [typed, setTyped] = useState("")
  const models = offered?.state === "read" ? offered.models : []
  const wanted = typed.trim()
  const matches = models.filter(({ value: model, name }) =>
    `${model} ${name}`.toLowerCase().includes(wanted.toLowerCase())
  )
  const isNew = wanted !== "" && !models.some((model) => model.value === wanted)
  return (
    <Command shouldFilter={false}>
      <CommandInput
        value={typed}
        onValueChange={setTyped}
        placeholder={t("search")}
      />
      <CommandList>
        {wanted === "" && noneLabel !== undefined ? (
          <ModelItem
            value="@none"
            name={noneLabel}
            checked={value === null}
            onPick={() => onPick(null)}
          />
        ) : null}
        {matches.map((model) => (
          <ModelItem
            key={model.value}
            value={model.value}
            name={model.name}
            checked={model.value === value}
            onPick={() => onPick(model.value)}
          />
        ))}
        {isNew ? (
          <ModelItem
            value={`@typed ${wanted}`}
            name={t("use", { model: wanted })}
            checked={wanted === value}
            onPick={() => onPick(wanted)}
          />
        ) : null}
      </CommandList>
      {offered?.state === "loading" ? (
        <p
          role="status"
          className="flex items-center gap-2 border-t px-3 py-2 text-xs text-muted-foreground"
        >
          <Loader2 aria-hidden className="size-3.5 animate-spin" />
          {t("reading")}
        </p>
      ) : null}
      {offered?.state === "failed" ? (
        <p
          role="alert"
          className="border-t px-3 py-2 text-xs break-words text-destructive"
        >
          {t("readFailed", { error: offered.message })}
        </p>
      ) : null}
    </Command>
  )
}

function ModelItem({
  value,
  name,
  checked,
  onPick,
}: {
  value: string
  name: string
  checked: boolean
  onPick: () => void
}) {
  return (
    <CommandItem value={value} onSelect={onPick}>
      <span className="min-w-0 flex-1 truncate">{name}</span>
      {checked ? <Check aria-hidden className="size-3.5" /> : null}
    </CommandItem>
  )
}
