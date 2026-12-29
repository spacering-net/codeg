"use client"

import { useMemo } from "react"
import { SpellCheck } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"

import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { SettingsSection } from "@/components/shared/settings-section"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"
import {
  MAX_TERM_CHARS,
  MAX_TERM_HEARD,
  MAX_TERMS,
  type VoiceSettings,
  type VoiceStatus,
} from "@/lib/voice/types"

import { formatTerms, isOverLimit, parseTerms } from "./terms"
import { useSaveVoiceChange, useTextDraft } from "./use-voice-settings"

const AUTOMATIC = "auto"

/**
 * The languages to choose from: the chosen model's, or in the cloud (whose
 * models do not say) every one the models here know. The one that is set
 * always shows, also when the model was changed to one without it.
 */
export function offeredLanguages(
  settings: VoiceSettings,
  status: VoiceStatus
): string[] {
  const chosen =
    settings.engine === "cloud"
      ? undefined
      : status.models.find((m) => m.id === settings.local.modelId)
  const codes = new Set(
    chosen ? chosen.languages : status.models.flatMap((m) => m.languages)
  )
  if (settings.language) codes.add(settings.language)
  return [...codes]
}

export function TextSection({
  settings,
  status,
}: {
  settings: VoiceSettings
  status: VoiceStatus
}) {
  const t = useTranslations("VoiceSettings.text")
  const locale = useLocale()
  const save = useSaveVoiceChange()

  const languages = useMemo(() => {
    const names = new Intl.DisplayNames([locale], { type: "language" })
    return offeredLanguages(settings, status)
      .map((code) => ({ code, name: names.of(code) ?? code }))
      .sort((a, b) => a.name.localeCompare(b.name, locale))
  }, [locale, settings, status])

  const terms = useTextDraft({
    saved: formatTerms(settings.terms),
    save: (text) => save((s) => ({ ...s, terms: parseTerms(text).terms })),
    // What went over a limit stays to be seen, and shortened.
    keepDraft: (text) => isOverLimit(parseTerms(text)),
  })
  const parsed = useMemo(() => parseTerms(terms.value), [terms.value])
  const problems = [
    parsed.tooMany ? t("termsTooMany", { count: MAX_TERMS }) : null,
    parsed.tooLong !== null
      ? t("termsTooLong", { word: parsed.tooLong, count: MAX_TERM_CHARS })
      : null,
    parsed.tooManyHeard !== null
      ? t("termsTooManyHeard", {
          word: parsed.tooManyHeard,
          count: MAX_TERM_HEARD,
        })
      : null,
  ].filter((line): line is string => line !== null)

  return (
    <SettingsSection icon={SpellCheck} title={t("title")}>
      <SettingCard>
        <SettingRow
          title={t("language")}
          description={t("languageHint")}
          htmlFor="voice-language"
          control={
            <Select
              value={settings.language ?? AUTOMATIC}
              onValueChange={(value) =>
                void save((s) => ({
                  ...s,
                  language: value === AUTOMATIC ? null : value,
                }))
              }
            >
              <SelectTrigger
                id="voice-language"
                size="sm"
                className="w-52 bg-background"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent align="end">
                <SelectItem value={AUTOMATIC}>{t("languageAuto")}</SelectItem>
                {languages.map(({ code, name }) => (
                  <SelectItem key={code} value={code}>
                    {name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          }
        />
        <SettingRow
          title={t("removeFillers")}
          description={t("removeFillersHint")}
          htmlFor="voice-remove-fillers"
          control={
            <Switch
              id="voice-remove-fillers"
              checked={settings.removeFillers}
              onCheckedChange={(removeFillers) =>
                void save((s) => ({ ...s, removeFillers }))
              }
            />
          }
        />
        <SettingRow
          title={t("terms")}
          description={t("termsHint")}
          htmlFor="voice-terms"
        >
          <Textarea
            id="voice-terms"
            dir="auto"
            value={terms.value}
            onChange={(event) => terms.onChange(event.target.value)}
            onBlur={terms.onBlur}
            placeholder={t("termsPlaceholder")}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={problems.length > 0}
            aria-describedby={
              problems.length > 0 ? "voice-terms-problems" : undefined
            }
            className="field-scrollbar max-h-72 min-h-28 bg-background font-mono text-xs md:text-xs"
          />
          {problems.length > 0 ? (
            <div
              id="voice-terms-problems"
              role="alert"
              className="space-y-0.5 text-xs leading-5 break-words text-destructive"
            >
              {problems.map((line) => (
                <p key={line}>{line}</p>
              ))}
            </div>
          ) : null}
        </SettingRow>
      </SettingCard>
    </SettingsSection>
  )
}
