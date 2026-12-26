"use client"

import { useMemo, useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  AntigravityModelLevelsEditor,
  parseAntigravityBindingModel,
  serializeAntigravityBindingModel,
} from "@/components/settings/antigravity-model-levels"
import { ClaudeModelTable } from "@/components/settings/claude-model-fields"
import type { CodexCatalogEndpoint } from "@/components/settings/codex-catalog-source"
import { CodexModelListEditor } from "@/components/settings/codex-model-list-editor"
import { ModelIdInputWithFetch } from "@/components/settings/provider-models"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Label } from "@/components/ui/label"
import {
  useProviderModels,
  type ProviderModelsState,
} from "@/hooks/use-provider-models"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { endpointUrl, modelsProtocolOf } from "@/lib/provider-binding"
import {
  parseClaudeProviderModel,
  parseCodexModelConfig,
  serializeClaudeProviderModel,
  serializeCodexModelConfig,
  type AgentType,
  type ModelProviderInfo,
  type ProviderProtocol,
} from "@/lib/types"

export interface ModelTableProps {
  kind: AgentType
  source: AgentInstanceId
  provider: ModelProviderInfo
  protocol: ProviderProtocol
  /** The models as the source has them, in the agent's own form. */
  value: string | null
}

/**
 * Which of a provider's models the agent uses for what: each agent's own
 * editor, on the provider's list.
 */
export function ModelTableDialog({
  open,
  onOpenChange,
  onSave,
  ...table
}: ModelTableProps & {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** Resolves to whether it was saved; why not is said elsewhere. */
  onSave: (value: string | null) => Promise<boolean>
}) {
  const t = useTranslations("SourceSettings.models")
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t("title")}</DialogTitle>
          <DialogDescription>
            {t("description", { name: table.provider.name })}
          </DialogDescription>
        </DialogHeader>
        {/* Mounted only while it is open: it begins with what is saved. */}
        <ModelTable
          {...table}
          onSave={onSave}
          onClose={() => onOpenChange(false)}
        />
      </DialogContent>
    </Dialog>
  )
}

function ModelTable({
  kind,
  source,
  provider,
  protocol,
  value,
  onSave,
  onClose,
}: ModelTableProps & {
  onSave: (value: string | null) => Promise<boolean>
  onClose: () => void
}) {
  const t = useTranslations("SourceSettings.models")
  const [draft, setDraft] = useState(value)
  const [saving, setSaving] = useState(false)
  const baseUrl = endpointUrl(provider, protocol) ?? ""
  const models = useProviderModels({
    protocol: modelsProtocolOf(protocol),
    baseUrl,
    providerId: provider.no_key ? null : provider.id,
    storedKey: provider.no_key ? { kind: "none" } : null,
  })

  const save = async () => {
    setSaving(true)
    const saved = await onSave(draft?.trim() || null)
    setSaving(false)
    if (saved) onClose()
  }

  return (
    <>
      {kind === "codex" ? (
        <CodexModels
          value={value}
          onChange={setDraft}
          baseUrl={baseUrl}
          providerId={provider.id}
          source={source}
        />
      ) : kind === "claude_code" ? (
        <ClaudeModels value={value} onChange={setDraft} state={models} />
      ) : kind === "antigravity" ? (
        <AntigravityModels value={value} onChange={setDraft} state={models} />
      ) : (
        <ModelId
          label={t("model")}
          value={draft ?? ""}
          onChange={setDraft}
          state={models}
        />
      )}
      <DialogFooter>
        <Button variant="outline" disabled={saving} onClick={onClose}>
          {t("cancel")}
        </Button>
        <Button
          disabled={saving || (draft ?? "") === (value ?? "")}
          onClick={() => void save()}
        >
          {saving ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("save")}
        </Button>
      </DialogFooter>
    </>
  )
}

function ModelId({
  label,
  value,
  onChange,
  state,
}: {
  label: string
  value: string
  onChange: (value: string) => void
  state: ProviderModelsState
}) {
  return (
    <div className="grid gap-1.5">
      <Label>{label}</Label>
      <ModelIdInputWithFetch
        value={value}
        onChange={onChange}
        state={state}
        aria-label={label}
      />
    </div>
  )
}

interface ModelsProps {
  /** As saved. */
  value: string | null
  onChange: (value: string | null) => void
  state: ProviderModelsState
}

/**
 * A model value in its parts while it is edited: its stored form is trimmed
 * and holds no row that is still without an id, so it can't be typed into.
 */
function useParts<T>(
  value: string | null,
  parse: (value: string | null) => T,
  serialize: (parts: T) => string | null,
  onChange: (value: string | null) => void
): [T, (parts: T) => void] {
  const [parts, setParts] = useState(() => parse(value))
  return [
    parts,
    (next) => {
      setParts(next)
      onChange(serialize(next))
    },
  ]
}

function ClaudeModels({ value, onChange, state }: ModelsProps) {
  const [models, setModels] = useParts(
    value,
    parseClaudeProviderModel,
    serializeClaudeProviderModel,
    onChange
  )
  return <ClaudeModelTable value={models} onChange={setModels} state={state} />
}

function CodexModels({
  value,
  onChange,
  baseUrl,
  providerId,
  source,
}: Omit<ModelsProps, "state"> & {
  baseUrl: string
  providerId: number
  source: AgentInstanceId
}) {
  const [list, setList] = useParts(
    value,
    parseCodexModelConfig,
    serializeCodexModelConfig,
    onChange
  )
  const endpoint = useMemo<CodexCatalogEndpoint>(
    () => ({
      baseUrl,
      keySource: { kind: "provider", providerId },
      source,
      showStatus: true,
    }),
    [baseUrl, providerId, source]
  )
  return (
    <CodexModelListEditor value={list} onChange={setList} endpoint={endpoint} />
  )
}

/** Antigravity is told which reasoning levels each model has. */
function AntigravityModels({ value, onChange, state }: ModelsProps) {
  const t = useTranslations("SourceSettings.models")
  const [models, setModels] = useParts(
    value,
    parseAntigravityBindingModel,
    serializeAntigravityBindingModel,
    onChange
  )
  return (
    <div className="grid gap-4">
      <ModelId
        label={t("model")}
        value={models.default ?? ""}
        onChange={(id) => setModels({ ...models, default: id })}
        state={state}
      />
      <AntigravityModelLevelsEditor
        rows={models.models ?? []}
        onChange={(rows) => setModels({ ...models, models: rows })}
        state={state}
      />
    </div>
  )
}
