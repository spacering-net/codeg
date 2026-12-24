"use client"

import { useId } from "react"
import { AudioLines } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { recommendModel } from "@/components/chat/composer/voice/recommend-model"
import { SettingsSection } from "@/components/shared/settings-section"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import { isDesktop } from "@/lib/transport"
import type {
  VoiceEngineKind,
  VoiceSettings,
  VoiceStatus,
} from "@/lib/voice/types"

import { useSaveVoiceChange } from "./use-voice-settings"

/** The model to start with where none was chosen: one that is here already. */
function readyModel(status: VoiceStatus, locale: string): string | null {
  const ready = status.models.filter((m) => m.state === "ready")
  const recommended = recommendModel(status, locale)
  return (ready.find((m) => m.id === recommended) ?? ready[0])?.id ?? null
}

export function EngineSection({
  settings,
  status,
}: {
  settings: VoiceSettings
  status: VoiceStatus
}) {
  const t = useTranslations("VoiceSettings.engine")
  const locale = useLocale()
  const save = useSaveVoiceChange()
  const baseId = useId()
  // In a browser "this machine" would be read as the one it runs on.
  const onServer = !isDesktop()

  const choices: { kind: VoiceEngineKind; label: string; hint: string }[] = [
    {
      kind: "local",
      label: onServer ? t("localServer") : t("local"),
      hint: onServer ? t("localServerHint") : t("localHint"),
    },
    { kind: "cloud", label: t("cloud"), hint: t("cloudHint") },
    { kind: "off", label: t("off"), hint: t("offHint") },
  ]

  const choose = (kind: VoiceEngineKind) =>
    save((s) => ({
      ...s,
      engine: kind,
      local:
        kind === "local" && s.local.modelId === null
          ? { ...s.local, modelId: readyModel(status, locale) }
          : s.local,
    }))

  return (
    <SettingsSection
      icon={AudioLines}
      title={t("title")}
      description={t("description")}
    >
      <RadioGroup
        // Never chosen: none is marked.
        value={settings.engine ?? ""}
        onValueChange={(value) => void choose(value as VoiceEngineKind)}
        aria-label={t("title")}
        className="gap-1.5"
      >
        {choices.map(({ kind, label, hint }) => {
          const id = `${baseId}-${kind}`
          return (
            <label
              key={kind}
              htmlFor={id}
              className="flex cursor-pointer items-start gap-3 rounded-xl border border-border/70 bg-muted/40 p-3 hover:bg-muted/60"
            >
              <RadioGroupItem
                id={id}
                value={kind}
                aria-label={label}
                aria-describedby={`${id}-hint`}
                className="mt-0.5"
              />
              <span className="min-w-0 space-y-1">
                <span className="block text-sm font-medium">{label}</span>
                <span
                  id={`${id}-hint`}
                  className="block text-xs leading-5 text-muted-foreground"
                >
                  {hint}
                </span>
              </span>
            </label>
          )
        })}
      </RadioGroup>
    </SettingsSection>
  )
}
