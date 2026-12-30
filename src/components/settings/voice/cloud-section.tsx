"use client"

import { useEffect, useState } from "react"
import { Cloud, Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"

import { useSettingsNavigate } from "@/components/settings/remote-access/settings-navigation"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import {
  SettingsError,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { listModelProviders } from "@/lib/api/model-providers"
import { toErrorMessage } from "@/lib/app-error"
import { endpointUrl } from "@/lib/provider-binding"
import type { ModelProviderInfo } from "@/lib/types"
import { voiceCloudTest } from "@/lib/voice/api"
import type { VoiceSettings, VoiceStatus } from "@/lib/voice/types"

import {
  useSaveVoiceChange,
  useTextDraft,
  useVoiceProblemText,
} from "./use-voice-settings"

/** The address audio would go to; the backend picks in the same order. */
function openAiUrl(provider: ModelProviderInfo): string | null {
  return (
    endpointUrl(provider, "openai_chat")?.trim() ||
    endpointUrl(provider, "openai_responses")?.trim() ||
    null
  )
}

function hostOf(url: string | null): string | null {
  if (!url) return null
  try {
    return new URL(url).host || null
  } catch {
    return null
  }
}

type Test =
  | { state: "running" }
  | { state: "done"; text: string }
  | { state: "failed"; error: unknown }

export function CloudSection({
  settings,
  status,
  remote,
}: {
  settings: VoiceSettings
  status: VoiceStatus
  /** This window's model providers are another computer's: do not offer
   *  them. */
  remote: boolean
}) {
  const t = useTranslations("VoiceSettings.cloud")
  const save = useSaveVoiceChange()
  const navigate = useSettingsNavigate()
  const { errorText } = useVoiceProblemText()

  /** `null` until read. */
  const [providers, setProviders] = useState<ModelProviderInfo[] | null>(null)
  const [providersError, setProvidersError] = useState<string | null>(null)
  useEffect(() => {
    if (remote) return
    let current = true
    listModelProviders().then(
      (all) => {
        if (current) setProviders(all.filter((p) => openAiUrl(p) !== null))
      },
      (error: unknown) => {
        if (current) setProvidersError(toErrorMessage(error))
      }
    )
    return () => {
      current = false
    }
  }, [remote])

  const { providerId } = settings.cloud
  const provider = providers?.find((p) => p.id === providerId) ?? null
  const model = useTextDraft({
    saved: settings.cloud.model,
    save: (text) =>
      save((s) => ({ ...s, cloud: { ...s.cloud, model: text.trim() } })),
  })
  const modelName = model.value.trim()

  // The status knows the provider that was saved, and only once a model is
  // named; where the audio goes is worth saying from the first pick.
  const host = provider ? hostOf(openAiUrl(provider)) : status.cloud?.host

  // A result belongs to what was tested: another provider or model hides it.
  const testKey = JSON.stringify([providerId, modelName])
  const [test, setTest] = useState<{ key: string; result: Test } | null>(null)
  const result = test?.key === testKey ? test.result : null
  const runTest = async () => {
    const finish = (next: Test) =>
      setTest((now) =>
        now?.key === testKey ? { key: testKey, result: next } : now
      )
    setTest({ key: testKey, result: { state: "running" } })
    try {
      const { text } = await voiceCloudTest({ providerId, model: modelName })
      finish({ state: "done", text: text.trim() })
    } catch (error) {
      finish({ state: "failed", error })
    }
  }

  return (
    <SettingsSection icon={Cloud} title={t("title")}>
      {providersError ? <SettingsError>{providersError}</SettingsError> : null}
      <SettingCard>
        {remote ? (
          <SettingRow
            title={t("provider")}
            control={
              <span className="text-sm text-muted-foreground">
                {status.cloud?.providerName ?? "—"}
              </span>
            }
          />
        ) : (
          <SettingRow
            title={t("provider")}
            description={
              providers?.length === 0 ? t("noProviders") : t("providerHint")
            }
            htmlFor="voice-cloud-provider"
            control={
              <Select
                value={provider ? String(provider.id) : ""}
                onValueChange={(value) => {
                  // Radix may report an empty value of its own as the items
                  // come in.
                  if (!value) return
                  void save((s) => ({
                    ...s,
                    cloud: { ...s.cloud, providerId: Number(value) },
                  }))
                }}
                disabled={!providers || providers.length === 0}
              >
                <SelectTrigger
                  id="voice-cloud-provider"
                  size="sm"
                  className="w-52 bg-background"
                >
                  <SelectValue placeholder={t("providerPlaceholder")} />
                </SelectTrigger>
                <SelectContent align="end">
                  {providers?.map((p) => (
                    <SelectItem key={p.id} value={String(p.id)}>
                      {p.name}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            }
          >
            <Button
              type="button"
              variant="link"
              size="xs"
              className="h-auto self-start p-0"
              onClick={() => navigate("/settings/model-providers")}
            >
              {t("manageProviders")}
            </Button>
          </SettingRow>
        )}
        <SettingRow
          title={t("model")}
          htmlFor="voice-cloud-model"
          control={
            <Input
              id="voice-cloud-model"
              value={model.value}
              onChange={(event) => model.onChange(event.target.value)}
              onBlur={model.onBlur}
              placeholder={t("modelPlaceholder")}
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              className="h-8 w-52 bg-background text-sm"
            />
          }
        />
      </SettingCard>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="min-w-0 text-xs leading-5 text-muted-foreground">
          {host ? t("sentTo", { host }) : null}
        </p>
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={
            providerId === null || !modelName || result?.state === "running"
          }
          onClick={() => void runTest()}
        >
          {result?.state === "running" ? (
            <>
              <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
              {t("testing")}
            </>
          ) : (
            t("test")
          )}
        </Button>
      </div>
      {result?.state === "failed" ? (
        <SettingsError>{errorText(result.error)}</SettingsError>
      ) : result?.state === "done" ? (
        <p role="status" className="text-xs leading-5 break-words">
          {result.text ? t("testOk", { text: result.text }) : t("testEmpty")}
        </p>
      ) : null}
    </SettingsSection>
  )
}
