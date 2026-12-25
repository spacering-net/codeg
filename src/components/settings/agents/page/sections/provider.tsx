"use client"

import type { ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Info } from "lucide-react"

import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { acceptsProvider } from "@/lib/provider-binding"
import type { AgentType, ModelProviderInfo } from "@/lib/types"

export interface ProviderBindingSelectProps {
  /** The bound provider in the page's draft (`draft.modelProviderId`). */
  value: number | null
  /** The providers serving a format this agent talks
   *  (`compatibleProviders`). */
  providers: readonly ModelProviderInfo[]
  /** The picked provider's id, as the select reports it. The page's handler
   *  binds the draft and rewrites the fields the binding fills. */
  onChange: (providerId: string) => void
}

/**
 * Picks the model provider an agent's draft is bound to: one field for every
 * agent whose auth mode reads a bound provider (Claude Code, Codex, Gemini
 * CLI), so they all bind the same way.
 */
export function ProviderBindingSelect({
  value,
  providers,
  onChange,
}: ProviderBindingSelectProps) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <div className="space-y-1.5">
      <label className="text-2xs text-muted-foreground">
        {t("selectModelProvider")}
      </label>
      {providers.length > 0 ? (
        <Select
          value={value != null ? String(value) : ""}
          onValueChange={onChange}
        >
          <SelectTrigger className="w-full">
            <SelectValue placeholder={t("selectModelProvider")} />
          </SelectTrigger>
          <SelectContent align="start">
            {providers.map((provider) => (
              <SelectItem key={provider.id} value={String(provider.id)}>
                {provider.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      ) : (
        <p className="text-2xs text-muted-foreground">
          {t("noModelProviderAvailable")}
        </p>
      )}
    </div>
  )
}

export interface AgentProviderSectionProps {
  kind: AgentType
  /** The agent's display name. */
  name: string
  /** The agent's own sign-in and endpoint fields, with a
   *  `ProviderBindingSelect` where its auth mode reads a bound provider. */
  children?: ReactNode
}

/**
 * The "Model provider" section: how the agent reaches a model. An agent that
 * can't bind Codeg's model providers says so here (DESIGN §8.6), above the
 * sign-in or endpoint it uses instead.
 */
export function AgentProviderSection({
  kind,
  name,
  children,
}: AgentProviderSectionProps) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <>
      {acceptsProvider(kind) ? null : (
        <p className="flex items-start gap-1.5 text-2xs text-muted-foreground">
          <Info className="mt-px h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          {t("providerSection.cannotBind", { name })}
        </p>
      )}
      {children}
    </>
  )
}
