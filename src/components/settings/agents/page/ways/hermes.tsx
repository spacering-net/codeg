"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { Wrench } from "lucide-react"
import { toast } from "sonner"

import { ModelIdInputWithFetch } from "@/components/settings/provider-models"
import { Button } from "@/components/ui/button"
import { useProviderModels } from "@/hooks/use-provider-models"
import {
  acpOpenHermesSetupTerminal,
  acpRevealHermesHome,
  acpUpdateHermesConfig,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { getActiveRemoteConnectionId, isDesktop } from "@/lib/transport"
import { HERMES_PROVIDERS, type HermesProviderKind } from "@/lib/types"

import { hermesConfigOf, hermesProvider } from "../hermes"
import { ownKey } from "../own-key"
import { useAgentPage } from "../use-agents"
import {
  CommandLine,
  WayDialog,
  WayField,
  WaySecret,
  WaySelect,
  WayText,
  type WayProps,
} from "./way-dialog"

export function HermesWay({ onClose }: WayProps) {
  const t = useTranslations("AcpAgentSettings")
  const { agent, write } = useAgentPage()
  const stored = hermesConfigOf(agent.config_json)
  const [form, setForm] = useState(stored)
  const provider = hermesProvider(form.provider)
  const storedKey = form.provider === stored.provider ? stored.apiKey : ""
  // An endpoint of the user's own: Hermes offers its models once it is stored.
  const listed = useProviderModels(
    form.provider === "custom"
      ? {
          protocol: "openai",
          baseUrl: form.baseUrl,
          ...ownKey(agent.agent_type, form.apiKey),
        }
      : null
  )
  const group = (kind: HermesProviderKind) =>
    HERMES_PROVIDERS.filter((one) => one.kind === kind).map((one) => ({
      value: one.id,
      label: one.label,
    }))

  return (
    <WayDialog
      title={t("ways.ownProviders", { name: agent.name })}
      form={form}
      problem={provider ? null : t("hermes.unsupportedProvider")}
      onSave={() =>
        write(agent.agent_type, () =>
          acpUpdateHermesConfig({
            provider: form.provider,
            // Left out, the stored one stays; a provider without a key field
            // has none to send.
            apiKey:
              provider?.kind === "apiKey" && form.apiKey !== storedKey
                ? form.apiKey
                : null,
            model: form.model,
            baseUrl: provider?.needsBaseUrl ? form.baseUrl : null,
          })
        )
      }
      onClose={onClose}
    >
      <WaySelect
        label={t("hermes.providerLabel")}
        hint={t("hermes.providerHint")}
        value={form.provider}
        options={
          provider ? [] : [{ value: form.provider, label: form.provider }]
        }
        groups={[
          { label: t("hermes.groupApiKey"), options: group("apiKey") },
          { label: t("hermes.groupOauth"), options: group("oauth") },
          { label: t("hermes.groupAws"), options: group("aws") },
        ]}
        onChange={(id) =>
          setForm({
            ...form,
            provider: id,
            apiKey: id === stored.provider ? stored.apiKey : "",
          })
        }
      />
      {provider?.kind === "apiKey" ? (
        <WaySecret
          label={t("ways.key")}
          hint={t("hermes.apiKeyHint")}
          value={form.apiKey}
          stored={storedKey}
          onChange={(apiKey) => setForm({ ...form, apiKey })}
          clearable={false}
        />
      ) : null}
      {provider?.needsBaseUrl ? (
        <WayText
          label={t("ways.address")}
          value={form.baseUrl}
          onChange={(baseUrl) => setForm({ ...form, baseUrl })}
          placeholder="https://api.example.com/v1"
        />
      ) : null}
      <WayField
        label={t("hermes.modelName")}
        hint={provider?.kind === "aws" ? t("hermes.awsHint") : undefined}
      >
        {(id) => (
          <ModelIdInputWithFetch
            id={id}
            value={form.model}
            onChange={(model) => setForm({ ...form, model })}
            state={form.provider === "custom" ? listed : null}
            placeholder="moonshotai/kimi-k2"
          />
        )}
      </WayField>
      <HermesSetup
        setupCommand={stored.setupCommand}
        hint={
          provider?.kind === "oauth"
            ? t("hermes.oauthHint")
            : t("hermes.setupHint")
        }
      />
    </WayDialog>
  )
}

/** Hermes' own setup needs a terminal and a browser: it is opened in one where
 *  this window is on the computer Codeg runs on, and shown as a command
 *  everywhere. */
function HermesSetup({
  setupCommand,
  hint,
}: {
  setupCommand: string
  hint: string
}) {
  const t = useTranslations("AcpAgentSettings")
  const local = isDesktop() && getActiveRemoteConnectionId() === null
  const start = (work: () => Promise<void>) => () => {
    work().catch((error: unknown) => {
      console.error("[Settings] hermes setup failed:", error)
      toast.error(toErrorMessage(error))
    })
  }
  return (
    <div className="grid gap-2 border-t pt-4">
      <span className="text-sm font-medium">{t("hermes.setupTitle")}</span>
      <p className="text-xs leading-5 text-muted-foreground">{hint}</p>
      {local ? (
        <div className="flex flex-wrap gap-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={start(() => acpOpenHermesSetupTerminal("setup"))}
          >
            <Wrench className="size-3.5" aria-hidden="true" />
            {t("hermes.runSetup")}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={start(() => acpOpenHermesSetupTerminal("model"))}
          >
            {t("hermes.configureModel")}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={start(acpRevealHermesHome)}
          >
            {t("hermes.openConfigFolder")}
          </Button>
        </div>
      ) : null}
      {setupCommand ? <CommandLine command={setupCommand} /> : null}
    </div>
  )
}
