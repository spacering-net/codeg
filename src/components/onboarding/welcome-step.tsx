"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Languages } from "lucide-react"

import { AppIcon } from "@/components/app-icon"
import { useAppI18n } from "@/components/i18n-provider"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { updateSystemLanguageSettings } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { APP_LOCALES, isAppLocale } from "@/lib/i18n"
import type { AppLocale, SystemLanguageSettings } from "@/lib/types"

import { StepFrame, type StepNav } from "./step-frame"

/**
 * Each language by its own name, whatever the page is shown in: whoever has
 * to change it may not read the current one.
 */
const LANGUAGE_NAMES: Record<AppLocale, string> = {
  en: "English",
  zh_cn: "简体中文",
  zh_tw: "繁體中文",
  ja: "日本語",
  ko: "한국어",
  es: "Español",
  de: "Deutsch",
  fr: "Français",
  pt: "Português",
  ar: "العربية",
  ru: "Русский",
}

const SYSTEM_VALUE = "system"
const LANGUAGE_ID = "onboarding-language"

export function WelcomeStep({ nav }: { nav: StepNav }) {
  const t = useTranslations("Onboarding.welcome")
  const tPage = useTranslations("Onboarding")
  const tLanguage = useTranslations("Language")
  const { languageSettings, languageSettingsLoaded, setLanguageSettings } =
    useAppI18n()
  const [saving, setSaving] = useState(false)
  const value =
    languageSettings.mode === "system"
      ? SYSTEM_VALUE
      : languageSettings.language

  const changeLanguage = async (next: string) => {
    let settings: SystemLanguageSettings
    if (next === SYSTEM_VALUE) {
      settings = { mode: "system", language: languageSettings.language }
    } else if (isAppLocale(next)) {
      settings = { mode: "manual", language: next }
    } else {
      return
    }
    setSaving(true)
    try {
      setLanguageSettings(await updateSystemLanguageSettings(settings))
    } catch (err) {
      toast.error(t("languageSaveFailed", { message: toErrorMessage(err) }))
    } finally {
      setSaving(false)
    }
  }

  return (
    <StepFrame
      nav={nav}
      hero={<AppIcon className="size-16" />}
      title={t("title")}
      description={t("tagline")}
      primary={{
        label: nav.task ? tPage("finish") : t("getStarted"),
        onClick: nav.onNext,
      }}
    >
      <SettingCard className="w-full max-w-sm text-start">
        <SettingRow
          className="px-4"
          icon={Languages}
          title={t("languageLabel")}
          htmlFor={LANGUAGE_ID}
          control={
            <Select
              value={value}
              onValueChange={(next) => void changeLanguage(next)}
              disabled={saving || !languageSettingsLoaded}
            >
              <SelectTrigger id={LANGUAGE_ID} className="w-44">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={SYSTEM_VALUE}>
                  {tLanguage("followSystem")}
                </SelectItem>
                {APP_LOCALES.map((locale) => (
                  <SelectItem key={locale} value={locale}>
                    {LANGUAGE_NAMES[locale]}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          }
        />
      </SettingCard>
    </StepFrame>
  )
}
