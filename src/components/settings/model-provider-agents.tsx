"use client"

import { useMemo, useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { AgentIcon } from "@/components/agent-icon"
import {
  AutoUseQuestion,
  readAgentsOf,
  toAskAbout,
  type AddedSource,
} from "@/components/settings/agents/sources/auto-use-question"
import {
  modelValueFor,
  needsModel,
} from "@/components/settings/agents/sources/source-models"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { useAcpAgents } from "@/hooks/use-acp-agents"
import { providerModelsRequest } from "@/hooks/use-provider-models"
import {
  parseAgentInstanceId,
  type AgentInstanceId,
} from "@/lib/agent-contract"
import { listProviderModels } from "@/lib/api"
import { addProviderSource, type ProviderTarget } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { modelsProtocolOf } from "@/lib/provider-binding"
import type {
  AgentType,
  ModelProviderInfo,
  ProviderEndpoint,
  ProviderProtocol,
} from "@/lib/types"
import { cn } from "@/lib/utils"
import { useSources } from "@/stores/sources-store"

/** An agent that takes model providers, with the formats it can talk, the
 *  one it prefers first. */
export interface ProviderAgent {
  kind: AgentType
  protocols: readonly ProviderProtocol[]
}

/** The agents turned on that take model providers, in the user's order;
 *  `null` until read. */
export function useProviderAgents(): ProviderAgent[] | null {
  const { kinds } = useSources()
  const { agents, fresh } = useAcpAgents()
  return useMemo(() => {
    if (!kinds || !fresh) return null
    const on = new Set(agents.filter((a) => a.enabled).map((a) => a.agent_type))
    return kinds.flatMap(({ kind, add }) =>
      on.has(kind) && add.protocols?.length
        ? [{ kind, protocols: add.protocols }]
        : []
    )
  }, [agents, fresh, kinds])
}

/** The agents of some sources, each once. */
export function kindsOf(
  sources: readonly { instance: AgentInstanceId }[]
): AgentType[] {
  return [
    ...new Set(
      sources.map(
        ({ instance }) => parseAgentInstanceId(instance)?.kind ?? instance
      )
    ),
  ]
}

/** "Claude Code, Codex", in the page's language. */
export function useAgentNames(): (kinds: readonly AgentType[]) => string {
  const t = useTranslations("ModelProviderSettings")
  const separator = t("listSeparator")
  return (kinds) => kinds.map((kind) => getAgentLabel(kind)).join(separator)
}

/** The first of the agent's formats that is served at one of `endpoints`. */
function sharedProtocol(
  agent: ProviderAgent,
  endpoints: readonly ProviderEndpoint[]
): ProviderProtocol | undefined {
  return agent.protocols.find((protocol) =>
    endpoints.some((endpoint) => endpoint.protocol === protocol)
  )
}

/** Those of `agents` that could use a provider serving `endpoints`. */
export function agentsServedBy(
  agents: readonly ProviderAgent[],
  endpoints: readonly ProviderEndpoint[]
): ProviderAgent[] {
  return agents.filter((agent) => sharedProtocol(agent, endpoints))
}

/** What to add for the `picked` agents, each in the format it prefers. */
export function providerTargets(
  agents: readonly ProviderAgent[],
  picked: readonly AgentType[],
  endpoints: readonly ProviderEndpoint[]
): ProviderTarget[] {
  return agents.flatMap((agent) => {
    const protocol = sharedProtocol(agent, endpoints)
    return protocol && picked.includes(agent.kind)
      ? [{ kind: agent.kind, protocol }]
      : []
  })
}

/**
 * What to add to use a provider for the `picked` agents. One whose own models
 * aren't among the `ids` it lists couldn't start there, so it is given
 * `model`, the first of them unless one was named; that can be changed on the
 * agent's page. While nothing is listed nobody can tell, and only a named one
 * is given.
 */
export function targetsOf(
  agents: readonly ProviderAgent[],
  picked: readonly AgentType[],
  endpoints: readonly ProviderEndpoint[],
  ids: readonly string[],
  model: string = ids[0] ?? ""
): ProviderTarget[] {
  return providerTargets(agents, picked, endpoints).map((target) => {
    const value =
      ids.length === 0 || needsModel(target.kind, ids)
        ? modelValueFor(target.kind, model)
        : null
    return value ? { ...target, model: value } : target
  })
}

/** The ids of a provider's models: the ones it is kept with, else what the
 *  service says it has; empty when it says nothing. */
async function modelIdsOf(provider: ModelProviderInfo): Promise<string[]> {
  const idsOf = (models: readonly { id: string }[]) =>
    models.map(({ id }) => id)
  if (provider.models.length > 0) return idsOf(provider.models)
  const [endpoint] = provider.endpoints
  const { request } = providerModelsRequest({
    protocol: modelsProtocolOf(endpoint.protocol),
    baseUrl: endpoint.baseUrl,
    providerId: provider.no_key ? null : provider.id,
    storedKey: provider.no_key ? { kind: "none" } : null,
  })
  if (!request) return []
  try {
    return idsOf((await listProviderModels(request)).models)
  } catch {
    return []
  }
}

/** Uses `provider` for the `picked` agents it serves; resolves to those of the
 *  new connections there is something to ask about. */
export async function addForAgents(
  provider: ModelProviderInfo,
  agents: readonly ProviderAgent[],
  picked: readonly AgentType[]
): Promise<AddedSource[]> {
  const { id: providerId, endpoints } = provider
  if (providerTargets(agents, picked, endpoints).length === 0) return []
  const known = await modelIdsOf(provider)
  const targets = targetsOf(agents, picked, endpoints, known)
  const added = await addProviderSource({ providerId, targets })
  const ids = added.map(({ id }) => id)
  await readAgentsOf(ids)
  return toAskAbout(ids)
}

/**
 * Which agents use a provider: the ones that already do are ticked for good
 * here (what an agent uses is taken away on its own page), the others can be
 * ticked. Nothing while there is no agent to offer.
 */
export function ProviderAgentsField({
  agents,
  endpoints,
  used,
  picked,
  onChange,
  title,
  disabled = false,
}: {
  agents: readonly ProviderAgent[]
  endpoints: readonly ProviderEndpoint[]
  /** The agents that use it already. */
  used: readonly AgentType[]
  picked: readonly AgentType[]
  onChange: (picked: AgentType[]) => void
  /** Its heading; none where the dialog's title says it. */
  title?: string
  disabled?: boolean
}) {
  const t = useTranslations("ModelProviderSettings")
  const served = agentsServedBy(agents, endpoints)
  const shown = agents.filter(
    (agent) => used.includes(agent.kind) || served.includes(agent)
  )
  if (shown.length === 0) return null
  return (
    <div className="space-y-1.5" role="group" aria-label={title ?? t("useFor")}>
      {title ? <span className="text-xs font-medium">{title}</span> : null}
      <div className="grid gap-1.5 sm:grid-cols-2">
        {shown.map(({ kind }) => {
          const already = used.includes(kind)
          return (
            <label
              key={kind}
              className={cn(
                "flex min-w-0 items-center gap-2 rounded-lg border px-2.5 py-2 text-xs",
                already || disabled
                  ? "text-muted-foreground"
                  : "cursor-pointer hover:bg-muted/50"
              )}
            >
              <Checkbox
                checked={already || picked.includes(kind)}
                disabled={already || disabled}
                onCheckedChange={(on) =>
                  onChange(
                    on === true
                      ? [...picked, kind]
                      : picked.filter((other) => other !== kind)
                  )
                }
              />
              <AgentIcon agentType={kind} className="size-4 shrink-0" />
              <span className="min-w-0 truncate">{getAgentLabel(kind)}</span>
              {already ? (
                <span className="ms-auto shrink-0 text-2xs">{t("inUse")}</span>
              ) : null}
            </label>
          )
        })}
      </div>
    </div>
  )
}

/** "Use for…" of one provider in the list: a connection for each agent
 *  ticked. */
export function ProviderAgentsDialog({
  provider,
  open,
  onOpenChange,
  onAdded,
}: {
  provider: ModelProviderInfo | null
  open: boolean
  onOpenChange: (open: boolean) => void
  onAdded: () => void
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        {provider ? (
          <ProviderAgentsQuestion
            key={provider.id}
            provider={provider}
            onClose={() => onOpenChange(false)}
            onAdded={onAdded}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  )
}

function ProviderAgentsQuestion({
  provider,
  onClose,
  onAdded,
}: {
  provider: ModelProviderInfo
  onClose: () => void
  onAdded: () => void
}) {
  const t = useTranslations("ModelProviderSettings")
  const names = useAgentNames()
  const agents = useProviderAgents() ?? []
  const [picked, setPicked] = useState<AgentType[]>([])
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [asked, setAsked] = useState<AddedSource[]>([])

  const add = async () => {
    setSaving(true)
    setError(null)
    try {
      const asking = await addForAgents(provider, agents, picked)
      toast.success(
        t("useForDone", { agents: names(picked), name: provider.name })
      )
      onAdded()
      if (asking.length > 0) setAsked(asking)
      else onClose()
    } catch (e) {
      setError(toErrorMessage(e))
      setSaving(false)
    }
  }

  if (asked.length > 0) {
    return <AutoUseQuestion asked={asked} onAnswered={onClose} />
  }
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("useForTitle", { name: provider.name })}</DialogTitle>
        <DialogDescription>{t("useForHint")}</DialogDescription>
      </DialogHeader>
      <ProviderAgentsField
        agents={agents}
        endpoints={provider.endpoints}
        used={kindsOf(provider.sources)}
        picked={picked}
        onChange={setPicked}
        disabled={saving}
      />
      {error ? <SettingsError>{error}</SettingsError> : null}
      <DialogFooter>
        <Button variant="outline" onClick={onClose} disabled={saving}>
          {t("cancel")}
        </Button>
        <Button
          onClick={() => void add()}
          disabled={saving || picked.length === 0}
        >
          {saving ? <Loader2 className="size-3.5 animate-spin" /> : null}
          {t("useForAdd")}
        </Button>
      </DialogFooter>
    </>
  )
}
