"use client"

import { useEffect, useId, useState } from "react"
import { useTranslations } from "next-intl"

import { ModelProviderDialog } from "@/components/settings/model-provider-dialog"
import { SettingRow } from "@/components/shared/setting-card"
import { Button } from "@/components/ui/button"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { SourceProvider, SourceSummary } from "@/lib/agent-contract"
import { listModelProviders } from "@/lib/api/model-providers"
import type { SourcePatch } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import {
  effectiveProtocol,
  endpointUrl,
  sharedProtocols,
} from "@/lib/provider-binding"
import type { SourceStatus } from "@/lib/source-label"
import type {
  AgentType,
  ModelProviderInfo,
  ProviderProtocol,
} from "@/lib/types"

import { ModelTableDialog } from "./model-table-dialog"
import { mainModelOf } from "./source-models"

/**
 * What a source has of its model provider: the way to the provider itself,
 * where the address and the key are, and which of its models are used how.
 */
export function ProviderRows({
  kind,
  source,
  provider,
  status,
  busy,
  onUpdate,
}: {
  kind: AgentType
  source: SourceSummary
  provider: SourceProvider
  status: SourceStatus
  busy: boolean
  onUpdate: (patch: SourcePatch) => Promise<boolean>
}) {
  const t = useTranslations("SourceSettings.detail")
  const tFormat = useTranslations("ModelProviderSettings.protocols")
  const tStatus = useTranslations("Sources.status")
  const formatId = useId()
  const [info, setInfo] = useState<ModelProviderInfo | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [editing, setEditing] = useState(false)
  const [picking, setPicking] = useState(false)

  const { id } = provider
  useEffect(() => {
    let live = true
    listModelProviders().then(
      (list) => {
        if (!live) return
        setInfo(list.find((one) => one.id === id) ?? null)
        setError(null)
      },
      (failure: unknown) => {
        if (live) setError(toErrorMessage(failure))
      }
    )
    return () => {
      live = false
    }
  }, [id])

  const protocol = effectiveProtocol(
    kind,
    info,
    provider.protocol as ProviderProtocol | undefined
  )
  const formats = info ? sharedProtocols(kind, info) : []
  const address = info ? endpointUrl(info, protocol) : null
  const model = provider.model ?? null
  // The provider is where it is put right.
  const isWrong =
    status.type === "no_address" ||
    status.type === "key_refused" ||
    status.type === "no_key"
  return (
    <>
      <SettingRow
        title={t("provider")}
        description={
          <>
            {provider.name}
            {address ? (
              <>
                {" · "}
                <span className="font-mono break-all">{address}</span>
              </>
            ) : null}
            {source.no_address ? (
              <span className="block text-destructive">
                {tStatus("no_address")}
              </span>
            ) : null}
            {error ? (
              <span role="alert" className="block text-destructive">
                {error}
              </span>
            ) : null}
          </>
        }
        control={
          <Button
            type="button"
            size="sm"
            variant={isWrong ? "default" : "outline"}
            disabled={!info}
            onClick={() => setEditing(true)}
          >
            {t("editProvider")}
          </Button>
        }
      />
      {formats.length > 1 && protocol ? (
        <SettingRow
          htmlFor={formatId}
          title={t("format")}
          control={
            <Select
              value={protocol}
              disabled={busy}
              onValueChange={(next) =>
                void onUpdate({
                  provider: { protocol: next as ProviderProtocol, model },
                })
              }
            >
              <SelectTrigger
                id={formatId}
                size="sm"
                className="w-60 bg-background"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent position="popper" align="end">
                {formats.map((format) => (
                  <SelectItem key={format} value={format}>
                    {tFormat(format)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          }
        />
      ) : null}
      <SettingRow
        title={t("modelTable")}
        description={mainModelOf(kind, model) ?? t("modelTableEmpty")}
        control={
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={!info || !protocol || busy}
            onClick={() => setPicking(true)}
          >
            {t("edit")}
          </Button>
        }
      />
      {info ? (
        <ModelProviderDialog
          provider={info}
          open={editing}
          onOpenChange={setEditing}
          onSaved={setInfo}
        />
      ) : null}
      {info && protocol ? (
        <ModelTableDialog
          kind={kind}
          source={source.id}
          provider={info}
          protocol={protocol}
          value={model}
          open={picking}
          onOpenChange={setPicking}
          onSave={(value) => onUpdate({ provider: { protocol, model: value } })}
        />
      ) : null}
    </>
  )
}
