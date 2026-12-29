"use client"

import { useId, useState, type FormEvent, type ReactNode } from "react"
import {
  Check,
  ExternalLink,
  Eye,
  EyeOff,
  Loader2,
  Plus,
  Trash2,
  X,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  AgentModelField,
  useAgentModel,
  type NamedModel,
} from "@/components/settings/agent-model-field"
import {
  kindsOf,
  useAgentNames,
  useProviderAgents,
} from "@/components/settings/model-provider-agents"
import {
  CUSTOM_PROVIDER,
  ProviderChoice,
  ProviderField,
  usePresetLabel,
  type ProviderPick,
} from "@/components/settings/model-provider-choice"
import {
  ModelIdListField,
  useProviderModelsErrorText,
} from "@/components/settings/provider-models"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { DialogFooter } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  parseProviderModelsError,
  useProviderModels,
  type ProviderModelsError,
} from "@/hooks/use-provider-models"
import type { Billing } from "@/lib/agent-contract"
import {
  createModelProvider,
  revealModelProviderKey,
  testModelProvider,
  updateModelProvider,
  type ModelProviderInput,
  type ModelProviderPatch,
} from "@/lib/api/model-providers"
import {
  toErrorMessage,
  toLocalizedErrorMessage,
  type AppErrorTranslator,
} from "@/lib/app-error"
import { openUrl } from "@/lib/platform"
import { modelsProtocolOf } from "@/lib/provider-binding"
import { findPreset } from "@/lib/provider-presets"
import { isReachedThroughRelay } from "@/lib/relay/embedded"
import {
  PROVIDER_PROTOCOLS,
  normalizeModelIds,
  type AgentType,
  type ModelProviderInfo,
  type ProviderEndpoint,
  type ProviderModelEntry,
  type ProviderProtocol,
} from "@/lib/types"

const NO_BILLING = "__none__"

interface EndpointRow {
  /** Stable React key; rows can be removed from the middle. */
  key: number
  protocol: ProviderProtocol
  baseUrl: string
}

let nextRowKey = 1
function rows(endpoints: readonly ProviderEndpoint[]): EndpointRow[] {
  return endpoints.map((e) => ({
    key: nextRowKey++,
    protocol: e.protocol,
    baseUrl: e.baseUrl,
  }))
}

/** The rows as the backend takes them: trimmed, the empty ones left out. */
export function endpointsOf(
  list: readonly Pick<EndpointRow, "protocol" | "baseUrl">[]
): ProviderEndpoint[] {
  return list
    .map((r) => ({ protocol: r.protocol, baseUrl: r.baseUrl.trim() }))
    .filter((e) => e.baseUrl.length > 0)
}

/** What a key was typed for. */
interface KeyPlace {
  presetId: string | null
  hosts: string[]
}

function hostsOf(endpoints: readonly ProviderEndpoint[]): string[] {
  return endpoints.map(({ baseUrl }) => {
    try {
      return new URL(baseUrl).host || baseUrl
    } catch {
      return baseUrl
    }
  })
}

/** Another service, or another host in the place of one: a host that was only
 *  added or taken away doesn't count. */
function isElsewhere(before: KeyPlace, now: KeyPlace): boolean {
  const kept = now.hosts.filter((host) => before.hosts.includes(host)).length
  return (
    before.presetId !== now.presetId ||
    (kept < now.hosts.length && kept < before.hosts.length)
  )
}

/** Ids to entries, keeping what was known about each id already. */
function entriesOf(
  ids: readonly string[],
  known: readonly ProviderModelEntry[]
): ProviderModelEntry[] {
  return ids.map((id) => known.find((m) => m.id === id) ?? { id })
}

type Fields = Required<Omit<ModelProviderInput, "apiKey">>

/** What of `fields` isn't as `stored`: only that is sent, since the rest may
 *  have been changed in another window meanwhile. */
function changesOf(
  fields: Fields,
  stored: ModelProviderInfo
): Omit<ModelProviderPatch, "id"> {
  const isSame = (a: unknown, b: unknown) =>
    JSON.stringify(a) === JSON.stringify(b)
  const idsOf = (models: readonly ProviderModelEntry[]) =>
    models.map((model) => model.id)
  const changes: Omit<ModelProviderPatch, "id"> = {}
  if (fields.name !== stored.name) changes.name = fields.name
  if (!isSame(fields.endpoints, endpointsOf(stored.endpoints))) {
    changes.endpoints = fields.endpoints
  }
  if (!isSame(idsOf(fields.models), idsOf(stored.models))) {
    changes.models = fields.models
  }
  if (fields.billing !== (stored.billing ?? null)) {
    changes.billing = fields.billing
  }
  if (fields.presetId !== stored.preset_id) {
    changes.presetId = fields.presetId ?? ""
  }
  if (fields.noKey !== stored.no_key) changes.noKey = fields.noKey
  return changes
}

/** What testing one of the endpoints said. */
interface TestLine {
  protocol: ProviderProtocol
  /** `null`: it works. */
  error: ProviderModelsError | null
}

export interface ModelProviderFormProps {
  /** The provider to edit; absent or `null`: a new one. */
  provider?: ModelProviderInfo | null
  /** What a new one is made from, chosen before; absent or `null`: that is
   *  the first question, and until it is answered the only one. */
  start?: string | null
  /** The agent a new one is made for, with the formats it can talk: only the
   *  services that serve one, and only these for an address of the user's own.
   *  It is asked for the model that agent runs on, too. */
  forAgent?: { kind: AgentType; protocols: readonly ProviderProtocol[] }
  /** The ones there are, to choose from as well; `onExisting` is told the id
   *  of the one taken instead of a new one. */
  existing?: readonly ModelProviderInfo[]
  onExisting?: (id: number) => void
  /** What else is asked before saving, by the endpoints entered so far. */
  children?: (endpoints: readonly ProviderEndpoint[]) => ReactNode
  /** Told once it is stored, with the model named for `forAgent`. The form
   *  waits for what this returns, and shows what it throws; saving again then
   *  sends only what changed since. */
  onSaved: (
    provider: ModelProviderInfo,
    named: NamedModel
  ) => void | Promise<void>
  onCancel: () => void
  /** "Cancel" and "Save" unless given. */
  cancelLabel?: string
  saveLabel?: string
}

/**
 * Add or edit a model provider: its key, one base URL per wire format it
 * serves, and the models it lists. A new one of a well-known service only
 * takes the key: the rest is known, or can be changed later. It is the content
 * of a dialog, with its own buttons; whoever shows it brings the dialog and
 * its title.
 */
export function ModelProviderForm({
  provider = null,
  start = null,
  forAgent,
  existing,
  onExisting,
  children,
  onSaved,
  onCancel,
  cancelLabel,
  saveLabel,
}: ModelProviderFormProps) {
  const t = useTranslations("ModelProviderSettings")
  const tRoot = useTranslations()
  const presetLabel = usePresetLabel()
  const agentNames = useAgentNames()
  const agents = useProviderAgents()
  const id = useId()
  const protocols = forAgent?.protocols

  /** The provider as this form stored it, once it did. */
  const [saved, setSaved] = useState<ModelProviderInfo | null>(null)
  const stored = saved ?? provider

  const [isChosen, setIsChosen] = useState(provider !== null || start !== null)
  /** `null`: an address of the user's own. */
  const [presetId, setPresetId] = useState<string | null>(() =>
    provider ? provider.preset_id : (findPreset(start)?.id ?? null)
  )
  const preset = findPreset(presetId)
  const keysUrl = preset?.keysUrl
  const [name, setName] = useState(
    () => provider?.name ?? (preset ? presetLabel(preset) : "")
  )
  const [apiKey, setApiKey] = useState("")
  const [keyPlace, setKeyPlace] = useState<KeyPlace>({ presetId, hosts: [] })
  /** The stored key, once it was shown or entered here. */
  const [revealed, setRevealed] = useState<string | null>(null)
  const [revealing, setRevealing] = useState(false)
  const [showKey, setShowKey] = useState(false)
  const [noKey, setNoKey] = useState(
    provider?.no_key ?? (preset !== null && !keysUrl)
  )
  const [endpointRows, setEndpointRows] = useState<EndpointRow[]>(() =>
    rows(
      provider?.endpoints ??
        preset?.endpoints ?? [
          { protocol: protocols?.[0] ?? "anthropic_messages", baseUrl: "" },
        ]
    )
  )
  const [modelIds, setModelIds] = useState<string[]>(
    () => provider?.models.map((m) => m.id) ?? []
  )
  const [billing, setBilling] = useState<Billing | null>(
    provider?.billing ?? null
  )
  /** The addresses are the stored ones, changed by hand at most, and not
   *  another service's. */
  const [hasStoredRows, setHasStoredRows] = useState(provider !== null)
  const [test, setTest] = useState<{
    key: string
    /** `null` while it runs. */
    lines: TestLine[] | null
  } | null>(null)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const endpoints = endpointsOf(endpointRows)
  /** The stored key goes only with the stored addresses: another service has
   *  its own key, even at the same address. */
  const takesStored = stored?.has_key === true && hasStoredRows
  const typedKey =
    takesStored && apiKey.trim() === revealed ? "" : apiKey.trim()
  const place: KeyPlace = { presetId, hosts: hostsOf(endpoints) }
  /** A typed key goes only where it was typed for: elsewhere the field is
   *  empty, and it has to be entered again. */
  const isKeyLost = typedKey !== "" && isElsewhere(keyPlace, place)
  const keyText = isKeyLost ? "" : apiKey
  /** A new key: what is in the field, unless that is the stored one. */
  const newKey = isKeyLost ? "" : typedKey
  const keepsStored = takesStored && !isKeyLost
  const keyKnown = noKey || newKey !== "" || keepsStored
  const asksAgain = !keyKnown && (isKeyLost || stored?.has_key === true)
  // A stored key is never sent through a relay, so there is nothing to show
  // before one is typed.
  const canShowKey = keyText !== "" || !takesStored || !isReachedThroughRelay()

  const usedProtocols = endpointRows.map((r) => r.protocol)
  const freeProtocols = (protocols ?? PROVIDER_PROTOCOLS).filter(
    (p) => !usedProtocols.includes(p)
  )
  const updateRow = (key: number, patch: Partial<EndpointRow>) =>
    setEndpointRows((current) =>
      current.map((r) => (r.key === key ? { ...r, ...patch } : r))
    )

  /** A well-known service: its addresses are right as they are. */
  const isShort = !provider && preset !== null

  // Models are listed through the endpoint the agent would use, else the first
  // that has a URL, with the key typed here or, editing, the stored one.
  const listing =
    protocols
      ?.map((one) => endpoints.find(({ protocol }) => protocol === one))
      .find((endpoint) => endpoint !== undefined) ?? endpoints[0]
  const providerModels = useProviderModels(
    listing
      ? {
          protocol: modelsProtocolOf(listing.protocol),
          baseUrl: listing.baseUrl,
          apiKey: noKey ? null : newKey,
          providerId: !noKey && keepsStored ? stored.id : null,
          storedKey: noKey ? { kind: "none" } : null,
        }
      : null
  )
  const agentModel = useAgentModel({
    kind: forAgent?.kind ?? null,
    models: providerModels,
    listed: modelIds,
    asks: isShort,
  })

  const choose = (next: ProviderPick) => {
    if (typeof next === "number") {
      onExisting?.(next)
      return
    }
    setIsChosen(true)
    setError(null)
    const picked = findPreset(next)
    if (stored && (picked?.id ?? null) === stored.preset_id) {
      // Back to what is stored: the key and the addresses it is for.
      setEndpointRows(rows(stored.endpoints))
      setHasStoredRows(true)
      setNoKey(stored.no_key)
      // One typed for another service is of no use here.
      if (keyPlace.presetId !== stored.preset_id) setApiKey("")
    } else if (picked) {
      setEndpointRows(rows(picked.endpoints))
      setHasStoredRows(false)
      setNoKey(!picked.keysUrl)
      // The stored key stays behind, shown or not.
      if (!typedKey) setApiKey("")
    }
    if (!picked) {
      setPresetId(null)
      return
    }
    // The name follows the preset until the user types their own.
    setName((current) =>
      !current.trim() || current === (preset ? presetLabel(preset) : "")
        ? presetLabel(picked)
        : current
    )
    setPresetId(picked.id)
    if (provider) return
    // These were another service's, and not all of it is on screen now.
    setModelIds([])
    setBilling(null)
    agentModel.setValue(null)
  }

  const toggleKey = async () => {
    if (showKey || keyText || !takesStored) {
      setShowKey(!showKey)
      return
    }
    setRevealing(true)
    try {
      const key = await revealModelProviderKey(stored.id)
      setRevealed(key)
      // Unless something was typed meanwhile.
      setApiKey((current) => (current === apiKey ? key : current))
      setShowKey(true)
    } catch (e) {
      setError(toErrorMessage(e))
    } finally {
      setRevealing(false)
    }
  }

  // A result belongs to what was tested: an edit hides it.
  const testKey = JSON.stringify([endpoints, noKey, newKey])
  const tested = test?.key === testKey ? test : null
  const testing = tested !== null && tested.lines === null
  const runTest = async () => {
    setTest({ key: testKey, lines: null })
    const lines = await Promise.all(
      endpoints.map(async (endpoint): Promise<TestLine> => {
        const { protocol } = endpoint
        try {
          const answer = await testModelProvider({
            id: noKey || newKey ? undefined : stored?.id,
            endpoint,
            apiKey: noKey || !newKey ? undefined : newKey,
          })
          const error = answer.ok
            ? null
            : {
                code: answer.code ?? "unknown",
                message: answer.message ?? t("testNoReason"),
                params: answer.params ?? {},
              }
          return { protocol, error }
        } catch (e) {
          return { protocol, error: parseProviderModelsError(e) }
        }
      })
    )
    setTest((now) => (now?.key === testKey ? { key: testKey, lines } : now))
  }

  const save = async () => {
    const wrong = !name.trim()
      ? t("nameRequired")
      : !keyKnown
        ? t("apiKeyRequired")
        : !endpoints.some((e) => !protocols || protocols.includes(e.protocol))
          ? t("endpointRequired")
          : null
    setError(wrong)
    if (wrong) return
    const key = noKey ? "" : newKey
    setSaving(true)
    try {
      const named = await agentModel.settle()
      if (!named) return
      // With the short form nothing else says which models there are, for the
      // agents it is used for later.
      const ids = isShort ? [...modelIds, named.model] : modelIds
      const fields: Fields = {
        name: name.trim(),
        endpoints,
        models: entriesOf(normalizeModelIds(ids), [
          ...(stored?.models ?? []),
          ...providerModels.models.map((m) => ({
            id: m.id,
            name: m.displayName,
            contextWindow: m.contextWindow,
          })),
        ]),
        billing,
        presetId,
        noKey,
      }
      let now = stored
      if (now) {
        const changes = changesOf(fields, now)
        if (key) {
          changes.apiKey = key
          // It is for the addresses shown here, whatever is stored by now.
          changes.endpoints = endpoints
        }
        // Saved as it is too: a key that was refused gets another chance.
        if (provider || Object.keys(changes).length > 0) {
          const answer = await updateModelProvider({ id: now.id, ...changes })
          now = answer.provider
          if (answer.updatedInTerminal.length > 0) {
            toast.info(
              t("terminalUpdated", {
                agents: agentNames(answer.updatedInTerminal),
              })
            )
          }
          for (const warning of answer.terminalWarnings) toast.warning(warning)
        }
      } else {
        now = await createModelProvider({ ...fields, apiKey: key })
      }
      setSaved(now)
      setHasStoredRows(true)
      // What is in the field is the stored key now, unless there is none.
      if (key || noKey) setRevealed(key || null)
      await onSaved(now, named)
    } catch (e) {
      const message = toLocalizedErrorMessage(
        e,
        tRoot as unknown as AppErrorTranslator
      )
      const inUse = /PROVIDER_ENDPOINT_IN_USE:(.+)/.exec(message)
      setError(inUse ? t("endpointInUse", { agents: inUse[1] }) : message)
    } finally {
      setSaving(false)
    }
  }

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    // The form is drawn in a portal of the page's own, maybe inside a form.
    event.stopPropagation()
    if (isChosen && !saving && !agentModel.isMissing) void save()
  }

  const choice = (
    <ProviderChoice
      label={provider ? t("preset") : t("choose")}
      value={isChosen ? (preset?.id ?? CUSTOM_PROVIDER) : null}
      existing={existing}
      protocols={protocols}
      // Once it is made, another choice would turn it into something else.
      disabled={saving || revealing || (!provider && saved !== null)}
      onChange={choose}
    >
      {keysUrl ? (
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="h-8 gap-1 text-xs"
          onClick={() => void openUrl(keysUrl)}
        >
          <ExternalLink className="h-3.5 w-3.5" />
          {t("getApiKey")}
        </Button>
      ) : null}
    </ProviderChoice>
  )
  const cancel = (
    <Button
      type="button"
      variant="outline"
      onClick={onCancel}
      disabled={saving}
    >
      {cancelLabel ?? t("cancel")}
    </Button>
  )
  // Laid out as below, so that the choice is the same one before and after.
  if (!isChosen) {
    return (
      <form onSubmit={submit} className="contents" noValidate>
        <div className="space-y-4">{choice}</div>
        <DialogFooter>{cancel}</DialogFooter>
      </form>
    )
  }

  return (
    <form onSubmit={submit} className="contents" noValidate>
      <div className="space-y-4">
        {choice}

        <ProviderField label={t("providerName")} htmlFor={`${id}-name`}>
          <Input
            id={`${id}-name`}
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder={t("providerNamePlaceholder")}
          />
        </ProviderField>

        <ProviderField label={t("apiKey")} htmlFor={`${id}-key`}>
          <div className="flex items-center gap-2">
            <Input
              id={`${id}-key`}
              type={showKey ? "text" : "password"}
              value={noKey ? "" : keyText}
              onChange={(e) => {
                setApiKey(e.target.value)
                setKeyPlace(place)
              }}
              disabled={noKey}
              autoComplete="off"
              spellCheck={false}
              placeholder={
                noKey
                  ? undefined
                  : keepsStored
                    ? `…${stored.key_hint ?? ""}`
                    : t("apiKeyPlaceholder")
              }
            />
            {canShowKey ? (
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={noKey || revealing}
                onClick={() => void toggleKey()}
                aria-label={showKey ? t("hideApiKey") : t("showApiKey")}
              >
                {revealing ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : showKey ? (
                  <EyeOff className="h-3.5 w-3.5" />
                ) : (
                  <Eye className="h-3.5 w-3.5" />
                )}
              </Button>
            ) : null}
          </div>
          {asksAgain ? (
            <p role="status" className="text-2xs text-muted-foreground">
              {t("apiKeyAgain")}
            </p>
          ) : keepsStored && !noKey ? (
            <p className="text-2xs text-muted-foreground">{t("apiKeyKeep")}</p>
          ) : null}
          {/* The well-known services that hand out keys all take one. */}
          {!keysUrl || noKey ? (
            <label className="flex w-fit cursor-pointer items-center gap-2 text-xs">
              <Checkbox
                checked={noKey}
                onCheckedChange={(on) => setNoKey(on === true)}
              />
              {t("noKey")}
            </label>
          ) : null}
        </ProviderField>

        {isShort ? null : (
          <div className="space-y-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-medium">{t("endpoints")}</span>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-7 gap-1 text-xs"
                disabled={freeProtocols.length === 0}
                onClick={() =>
                  setEndpointRows((current) => [
                    ...current,
                    ...rows([{ protocol: freeProtocols[0], baseUrl: "" }]),
                  ])
                }
              >
                <Plus className="h-3.5 w-3.5" />
                {t("addEndpoint")}
              </Button>
            </div>
            <p className="text-2xs text-muted-foreground">
              {t("endpointsHint")}
            </p>
            {endpointRows.map((row) => {
              // Its sources talk to it in this format: it can move to another
              // address, not go.
              const users = kindsOf(
                (stored?.sources ?? []).filter(
                  (source) => source.protocol === row.protocol
                )
              )
              const usable = agents?.filter((agent) =>
                agent.protocols.includes(row.protocol)
              )
              return (
                <div
                  key={row.key}
                  className="space-y-1 rounded-md border px-2.5 py-2"
                >
                  {/* A narrow screen: the format and its remove button over
                      the URL, which gets the full width. */}
                  <div className="flex flex-wrap items-center gap-2 sm:flex-nowrap">
                    <Select
                      value={row.protocol}
                      disabled={users.length > 0}
                      onValueChange={(value) => {
                        if (!value) return
                        updateRow(row.key, {
                          protocol: value as ProviderProtocol,
                        })
                      }}
                    >
                      <SelectTrigger
                        className="h-8 shrink-0 text-xs max-sm:w-auto max-sm:min-w-0 max-sm:flex-1 sm:w-48"
                        aria-label={t("protocol")}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {PROVIDER_PROTOCOLS.filter(
                          (p) => p === row.protocol || freeProtocols.includes(p)
                        ).map((p) => (
                          <SelectItem key={p} value={p}>
                            {t(`protocols.${p}`)}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                    <Input
                      className="h-8 flex-1 font-mono text-xs max-sm:order-last max-sm:basis-full"
                      value={row.baseUrl}
                      onChange={(e) =>
                        updateRow(row.key, { baseUrl: e.target.value })
                      }
                      // It is complete: a key typed before is for it.
                      onBlur={() => {
                        if (newKey) setKeyPlace(place)
                      }}
                      placeholder={t(`protocolUrlPlaceholder.${row.protocol}`)}
                      aria-label={t("baseUrl")}
                    />
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      className="h-7 w-7 shrink-0 text-destructive"
                      disabled={endpointRows.length <= 1 || users.length > 0}
                      onClick={() =>
                        setEndpointRows((current) =>
                          current.filter((r) => r.key !== row.key)
                        )
                      }
                      aria-label={t("removeEndpoint")}
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                  {users.length > 0 ? (
                    <p className="text-2xs text-muted-foreground">
                      {t("endpointInUse", { agents: agentNames(users) })}
                    </p>
                  ) : usable ? (
                    <p className="text-2xs text-muted-foreground">
                      {usable.length > 0
                        ? t("usableBy", {
                            agents: agentNames(usable.map((a) => a.kind)),
                          })
                        : t("usableByNone")}
                    </p>
                  ) : null}
                </div>
              )
            })}
          </div>
        )}

        {/* For an agent the one it runs on is asked for instead. */}
        {isShort && forAgent ? null : (
          <ModelIdListField
            ids={modelIds}
            onChange={setModelIds}
            state={providerModels}
            title={t("models")}
            hint={t("modelsHint")}
          />
        )}

        {isShort ? null : (
          <ProviderField label={t("billing")} htmlFor={`${id}-billing`}>
            <Select
              value={billing ?? preset?.billing ?? NO_BILLING}
              onValueChange={(value) => {
                // Radix may report an empty value of its own as the items
                // change.
                if (!value) return
                setBilling(
                  value === NO_BILLING || value === preset?.billing
                    ? null
                    : (value as Billing)
                )
              }}
            >
              <SelectTrigger
                id={`${id}-billing`}
                className="h-8 w-full text-xs sm:w-52"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {preset?.billing ? null : (
                  <SelectItem value={NO_BILLING}>
                    {t("billingUnset")}
                  </SelectItem>
                )}
                <SelectItem value="metered">{t("billingMetered")}</SelectItem>
                <SelectItem value="plan">{t("billingPlan")}</SelectItem>
              </SelectContent>
            </Select>
          </ProviderField>
        )}

        <AgentModelField field={agentModel} />
        {children?.(endpoints)}

        {tested?.lines ? <TestResult lines={tested.lines} /> : null}
        {error ? <SettingsError>{error}</SettingsError> : null}
      </div>

      <DialogFooter>
        {cancel}
        <Button
          type="button"
          variant="outline"
          disabled={!keyKnown || endpoints.length === 0 || testing || saving}
          onClick={() => void runTest()}
        >
          {testing && <Loader2 className="size-3.5 animate-spin" />}
          {t("test")}
        </Button>
        <Button type="submit" disabled={saving || agentModel.isMissing}>
          {saving && <Loader2 className="size-3.5 animate-spin" />}
          {saveLabel ?? t("save")}
        </Button>
      </DialogFooter>
    </form>
  )
}

/** One line when everything answered, else each endpoint's own. */
function TestResult({ lines }: { lines: readonly TestLine[] }) {
  const t = useTranslations("ModelProviderSettings")
  const errorText = useProviderModelsErrorText()
  if (lines.every((line) => !line.error)) {
    return (
      <p
        role="status"
        className="flex items-center gap-1.5 text-xs text-emerald-600 dark:text-emerald-400"
      >
        <Check className="size-3.5 shrink-0" />
        {t("testOk")}
      </p>
    )
  }
  return (
    <div role="status" className="space-y-1 text-xs">
      {lines.map(({ protocol, error }) => (
        <p key={protocol} className="flex gap-1.5">
          <span className="flex h-4 shrink-0 items-center">
            {error ? (
              <X className="size-3.5 text-destructive" />
            ) : (
              <Check className="size-3.5 text-emerald-600 dark:text-emerald-400" />
            )}
          </span>
          <span className="min-w-0 break-words">
            {error
              ? t("testLineFailed", {
                  protocol: t(`protocols.${protocol}`),
                  message: errorText(error),
                })
              : t("testLineOk", { protocol: t(`protocols.${protocol}`) })}
          </span>
        </p>
      ))}
      <p className="text-2xs text-muted-foreground">{t("testFailedHint")}</p>
    </div>
  )
}
