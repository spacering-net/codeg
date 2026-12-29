"use client"

import { useEffect, useRef, useState } from "react"
import { AudioWaveform, Loader2, Mic, Square } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import {
  SettingsError,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { useVoiceStore } from "@/lib/voice/store"
import type { VoiceSettings, VoiceStatus } from "@/lib/voice/types"

import {
  startTryIt,
  type TryIt,
  type TryItState,
  type TryStep,
  type TryStepName,
} from "./try-it"
import { useVoiceProblemText } from "./use-voice-settings"

const STEPS: readonly TryStepName[] = ["recognized", "cleaned", "polished"]

/**
 * Tells apart what a poor text comes from: a microphone that hears nothing
 * (play it back), a model that mishears, or a step after it that changes too
 * much.
 */
export function TryItSection({
  settings,
  status,
}: {
  settings: VoiceSettings
  status: VoiceStatus
}) {
  const t = useTranslations("VoiceSettings.tryIt")
  const tb = useTranslations("Voice.bar")
  const locale = useLocale()
  const { errorText, problemText } = useVoiceProblemText()
  const [state, setState] = useState<TryItState | null>(null)
  const trial = useRef<TryIt | null>(null)

  useEffect(
    () => () => {
      trial.current?.dispose()
      trial.current = null
    },
    []
  )

  const record = () => {
    trial.current?.dispose()
    trial.current = startTryIt({
      settings: () => useVoiceStore.getState().settings ?? settings,
      uiLocale: locale,
      onChange: setState,
    })
  }

  const phase = state?.phase ?? "done"
  return (
    <SettingsSection
      icon={AudioWaveform}
      title={t("title")}
      description={t("description")}
      control={
        phase === "recording" ? (
          <Button
            type="button"
            size="sm"
            variant="destructive"
            onClick={() => trial.current?.stop()}
          >
            <Square className="size-3.5" aria-hidden="true" />
            {t("stop")}
          </Button>
        ) : (
          <Button
            type="button"
            size="sm"
            disabled={phase !== "done" || !status.ready}
            onClick={record}
          >
            {phase === "done" ? (
              <Mic className="size-3.5" aria-hidden="true" />
            ) : (
              <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
            )}
            {t("record")}
          </Button>
        )
      }
    >
      {!status.ready && status.problem && phase === "done" ? (
        <p className="text-xs leading-5 text-muted-foreground">
          {problemText(status.problem)}
        </p>
      ) : null}
      {phase === "starting" || phase === "recording" ? (
        <p role="status" className="text-xs text-muted-foreground tabular-nums">
          {phase === "starting"
            ? tb("starting")
            : t("recording", { seconds: state?.seconds ?? 0 })}
        </p>
      ) : null}
      {state?.error ? (
        <SettingsError>{errorText(state.error)}</SettingsError>
      ) : null}
      {state?.audioUrl ? (
        <SettingCard>
          <SettingRow title={t("playback")}>
            <audio controls src={state.audioUrl} className="h-9 w-full" />
          </SettingRow>
          {STEPS.map((name) => {
            const step = state.steps[name]
            return step ? <StepRow key={name} name={name} step={step} /> : null
          })}
        </SettingCard>
      ) : null}
    </SettingsSection>
  )
}

function StepRow({ name, step }: { name: TryStepName; step: TryStep }) {
  const t = useTranslations("VoiceSettings.tryIt")
  const locale = useLocale()
  const { errorText } = useVoiceProblemText()

  return (
    <SettingRow
      title={t(name)}
      control={
        step.state === "done" ? (
          <span className="text-xs text-muted-foreground tabular-nums">
            {t("took", {
              seconds: new Intl.NumberFormat(locale, {
                minimumFractionDigits: 1,
                maximumFractionDigits: 1,
              }).format(step.ms / 1000),
            })}
          </span>
        ) : step.state === "running" ? (
          <Loader2
            className="size-3.5 animate-spin text-muted-foreground"
            aria-hidden="true"
          />
        ) : null
      }
    >
      {step.state === "failed" ? (
        <p role="alert" className="text-xs leading-5 text-destructive">
          {errorText(step.error)}
        </p>
      ) : step.state === "off" ? (
        <p className="text-xs text-muted-foreground">{t("polishOff")}</p>
      ) : step.state === "done" ? (
        step.text ? (
          <p
            dir="auto"
            className="text-sm leading-6 break-words whitespace-pre-wrap select-text"
          >
            {step.text}
          </p>
        ) : (
          <p className="text-xs text-muted-foreground">{t("nothing")}</p>
        )
      ) : null}
    </SettingRow>
  )
}
