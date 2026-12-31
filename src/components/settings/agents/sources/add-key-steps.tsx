"use client"

import { useEffect, useState, type FormEvent, type ReactNode } from "react"
import { Boxes, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  AgentModelField,
  useAgentModel,
  type NamedModel,
} from "@/components/settings/agent-model-field"
import {
  ProviderAgentsField,
  kindsOf,
  targetsOf,
  useProviderAgents,
  useTargetCheck,
} from "@/components/settings/model-provider-agents"
import {
  ProviderChoice,
  type ProviderPick,
} from "@/components/settings/model-provider-choice"
import { ModelProviderForm } from "@/components/settings/model-provider-form"
import { SettingCard } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { DialogFooter } from "@/components/ui/dialog"
import { useProviderModels } from "@/hooks/use-provider-models"
import { useRead } from "@/hooks/use-read"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
  type KindSources,
} from "@/lib/agent-contract"
import { listModelProviders } from "@/lib/api/model-providers"
import {
  addBuiltInSource,
  addKeySource,
  addProviderSource,
  listBuiltInProviders,
  type BuiltInProvider,
  type ProviderTarget,
} from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { endpointUrl, modelsProtocolOf } from "@/lib/provider-binding"
import { nativeProviderLabel } from "@/lib/source-label"
import type {
  AgentType,
  ModelProviderInfo,
  ProviderEndpoint,
  ProviderProtocol,
} from "@/lib/types"

import { KeyFields, filledIn } from "./key-fields"
import { modelValueFor } from "./source-models"
import { WayButton } from "./source-ways"

interface StepProps {
  current: KindSources
  agent: string
  /** It is in the list now, and `others` in those of other agents. */
  onAdded: (
    id: AgentInstanceId,
    others?: AgentInstanceId[]
  ) => void | Promise<void>
  onBack: () => void
  backLabel: string
}

function Waiting({ children }: { children: string }) {
  return (
    <p
      role="status"
      className="flex items-center gap-2 text-sm text-muted-foreground"
    >
      <Loader2 aria-hidden className="size-4 animate-spin" />
      {children}
    </p>
  )
}

/**
 * A key of any vendor: one of the model providers there are, or a new one,
 * which is kept with them.
 */
export function ProviderStep({
  current,
  onAdded,
  onBack,
  backLabel,
}: StepProps) {
  const t = useTranslations("SourceSettings.provider")
  const { kind } = current
  const agents = useProviderAgents() ?? []
  const check = useTargetCheck()
  const { value: providers, error } = useRead(listModelProviders)
  /** What was chosen outside the form of a new one. */
  const [pick, setPick] = useState<ProviderPick | null>(null)
  const [others, setOthers] = useState<AgentType[]>([])
  if (providers === null && !error) return <Waiting>{t("loading")}</Waiting>

  const protocols = current.add.protocols ?? []
  const existing = (providers ?? []).filter(
    (provider) =>
      protocols.some((protocol) => endpointUrl(provider, protocol)) &&
      !kindsOf(provider.sources).includes(kind)
  )
  const choose = (next: ProviderPick) => {
    setPick(next)
    setOthers([])
  }

  const use = async (
    provider: ModelProviderInfo,
    { model, ids: known }: NamedModel
  ) => {
    const protocol = protocols.find((one) => endpointUrl(provider, one))
    if (!protocol) return
    const mine: ProviderTarget = { kind, protocol }
    const value = modelValueFor(kind, model)
    if (value) mine.model = value
    const targets = [
      mine,
      ...targetsOf(
        agents,
        others,
        provider.endpoints,
        known,
        model || provider.models[0]?.id
      ),
    ]
    check(targets)
    const added = await addProviderSource({ providerId: provider.id, targets })
    const ids = added.map(({ id }) => id)
    const isMine = (id: AgentInstanceId) =>
      parseAgentInstanceId(id)?.kind === kind
    const id = ids.find(isMine)
    if (id)
      await onAdded(
        id,
        ids.filter((other) => !isMine(other))
      )
  }

  const alsoFor = (
    endpoints: readonly ProviderEndpoint[],
    used: readonly AgentType[] = []
  ) => (
    <ProviderAgentsField
      title={t("alsoFor")}
      agents={agents.filter((one) => one.kind !== kind)}
      endpoints={endpoints}
      used={used}
      picked={others}
      onChange={setOthers}
    />
  )

  const picked = existing.find(({ id }) => id === pick)
  if (picked) {
    return (
      <UseProvider
        key={picked.id}
        kind={kind}
        protocols={protocols}
        provider={picked}
        existing={existing}
        onChoose={choose}
        onUse={(named) => use(picked, named)}
        onBack={onBack}
        backLabel={backLabel}
      >
        {alsoFor(picked.endpoints, kindsOf(picked.sources))}
      </UseProvider>
    )
  }
  return (
    <>
      {error ? <SettingsError>{error}</SettingsError> : null}
      <ModelProviderForm
        start={typeof pick === "string" ? pick : null}
        forAgent={{ kind, protocols }}
        existing={existing}
        onExisting={choose}
        onSaved={use}
        onCancel={onBack}
        cancelLabel={backLabel}
        saveLabel={t("add")}
      >
        {(endpoints) => (
          <>
            {alsoFor(endpoints)}
            <p className="text-xs leading-5 text-muted-foreground">
              {t("kept")}
            </p>
          </>
        )}
      </ModelProviderForm>
    </>
  )
}

/** One of the model providers there are: which model the agent runs on there,
 *  and which other agents use it too (`children`). */
function UseProvider({
  kind,
  protocols,
  provider,
  existing,
  onChoose,
  onUse,
  onBack,
  backLabel,
  children,
}: {
  kind: AgentType
  protocols: readonly ProviderProtocol[]
  provider: ModelProviderInfo
  existing: readonly ModelProviderInfo[]
  onChoose: (pick: ProviderPick) => void
  onUse: (named: NamedModel) => Promise<void>
  onBack: () => void
  backLabel: string
  children: ReactNode
}) {
  const t = useTranslations("SourceSettings.provider")
  const tForm = useTranslations("ModelProviderSettings")
  const [adding, setAdding] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const protocol = protocols.find((one) => endpointUrl(provider, one))
  const models = useProviderModels(
    protocol
      ? {
          protocol: modelsProtocolOf(protocol),
          baseUrl: endpointUrl(provider, protocol) ?? "",
          providerId: provider.no_key ? null : provider.id,
          storedKey: provider.no_key ? { kind: "none" } : null,
        }
      : null
  )
  const agentModel = useAgentModel({
    kind,
    models,
    listed: provider.models.map(({ id }) => id),
    asks: true,
  })

  const add = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    event.stopPropagation()
    if (adding || agentModel.isMissing) return
    setAdding(true)
    setError(null)
    try {
      const named = await agentModel.settle()
      if (named) await onUse(named)
    } catch (failure) {
      setError(toErrorMessage(failure))
    } finally {
      setAdding(false)
    }
  }
  return (
    <form onSubmit={(event) => void add(event)} className="contents" noValidate>
      <div className="space-y-4">
        <ProviderChoice
          label={tForm("choose")}
          value={provider.id}
          existing={existing}
          protocols={protocols}
          disabled={adding}
          onChange={onChoose}
        />
        <AgentModelField field={agentModel} />
        {children}
      </div>
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button
          type="button"
          variant="outline"
          disabled={adding}
          onClick={onBack}
        >
          {backLabel}
        </Button>
        <Button type="submit" disabled={adding || agentModel.isMissing}>
          {adding ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("add")}
        </Button>
      </DialogFooter>
    </form>
  )
}

/** A key of the agent's own vendor. */
export function VendorKeyStep({
  current,
  onAdded,
  onBack,
  backLabel,
}: StepProps) {
  const t = useTranslations("SourceSettings.key")
  const [values, setValues] = useState<Record<string, string>>({})
  const [adding, setAdding] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const form = current.add.key
  if (!form) return null
  const env = filledIn(values)

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    event.stopPropagation()
    if (adding || !env[form.env]) return
    setAdding(true)
    setError(null)
    addKeySource({ kind: current.kind, env }).then(
      ({ id }) => onAdded(id),
      (failure: unknown) => {
        setAdding(false)
        setError(toErrorMessage(failure))
      }
    )
  }
  return (
    <form onSubmit={submit} className="contents" noValidate>
      <div className="space-y-4">
        <KeyFields
          form={form}
          values={values}
          disabled={adding}
          autoFocus
          onChange={setValues}
        />
      </div>
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button
          type="button"
          variant="outline"
          disabled={adding}
          onClick={onBack}
        >
          {backLabel}
        </Button>
        <Button type="submit" disabled={adding || !env[form.env]}>
          {adding ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("add")}
        </Button>
      </DialogFooter>
    </form>
  )
}

/**
 * One of the providers the agent itself is connected to. Only the agent can
 * say which those are, and it takes its time: leaving is possible all along.
 */
export function BuiltInStep({
  current,
  agent,
  onAdded,
  onBack,
  backLabel,
}: StepProps) {
  const t = useTranslations("SourceSettings.builtIn")
  const { kind } = current
  const [providers, setProviders] = useState<BuiltInProvider[] | null>(null)
  /** Why it couldn't be asked. */
  const [unread, setUnread] = useState<string | null>(null)
  const [tries, setTries] = useState(1)
  const [adding, setAdding] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let live = true
    listBuiltInProviders(kind).then(
      (list) => {
        if (live) setProviders(list)
      },
      (failure: unknown) => {
        if (live) setUnread(toErrorMessage(failure))
      }
    )
    return () => {
      live = false
    }
  }, [kind, tries])

  const add = (provider: BuiltInProvider) => {
    setAdding(provider.id)
    setError(null)
    // Later only its id is known, so the agent's own name for it is kept.
    const name = provider.label === provider.id ? {} : { name: provider.label }
    addBuiltInSource({ kind, nativeProvider: provider.id, ...name }).then(
      ({ id }) => onAdded(id),
      (failure: unknown) => {
        setAdding(null)
        setError(toErrorMessage(failure))
      }
    )
  }

  const offered = providers?.filter(
    ({ id }) => !current.sources.some((source) => source.native_provider === id)
  )
  return (
    <>
      {unread ? (
        <SettingsError>{unread}</SettingsError>
      ) : offered === undefined ? (
        <div className="space-y-1">
          <Waiting>{t("loading", { agent })}</Waiting>
          <p className="ps-6 text-xs text-muted-foreground">{t("slow")}</p>
        </div>
      ) : offered.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t("none", { agent })}</p>
      ) : (
        <SettingCard>
          {offered.map((provider) => (
            <WayButton
              key={provider.id}
              icon={Boxes}
              title={
                provider.label === provider.id
                  ? nativeProviderLabel(kind, provider.id)
                  : provider.label
              }
              hint={provider.account}
              busy={adding === provider.id}
              disabled={adding !== null}
              onClick={() => add(provider)}
            />
          ))}
        </SettingCard>
      )}
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onBack}>
          {backLabel}
        </Button>
        {unread ? (
          <Button
            type="button"
            onClick={() => {
              setUnread(null)
              setTries(tries + 1)
            }}
          >
            {t("retry")}
          </Button>
        ) : null}
      </DialogFooter>
    </>
  )
}
