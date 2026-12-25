"use client"

import { useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { ArrowDown, Languages } from "lucide-react"

import { AppIcon } from "@/components/app-icon"
import { useAppI18n } from "@/components/i18n-provider"
import { Button } from "@/components/ui/button"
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

import { onboardingSectionId } from "./onboarding-steps"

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
}

const SYSTEM_VALUE = "system"

interface WelcomeSectionProps {
  /** Shows "Get started" (the agents section isn't unlocked yet). */
  showGetStarted: boolean
  onGetStarted: () => void
}

export function WelcomeSection({
  showGetStarted,
  onGetStarted,
}: WelcomeSectionProps) {
  const t = useTranslations("Onboarding.welcome")
  const tLanguage = useTranslations("Language")
  const { languageSettings, languageSettingsLoaded, setLanguageSettings } =
    useAppI18n()
  const [saving, setSaving] = useState(false)
  const id = onboardingSectionId("welcome")
  const headingId = `${id}-heading`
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
    <section
      id={id}
      aria-labelledby={headingId}
      className="flex scroll-mt-6 flex-col items-center gap-5 px-2 pt-6 pb-2 text-center"
    >
      <span aria-hidden>
        <AppIcon className="size-14" />
      </span>
      <div className="space-y-2">
        <h1 id={headingId} className="text-2xl font-semibold tracking-tight">
          {t("title")}
        </h1>
        <p className="text-sm text-muted-foreground">{t("tagline")}</p>
      </div>
      <div className="flex items-center gap-2">
        <Languages className="size-4 text-muted-foreground" aria-hidden />
        <label
          htmlFor="onboarding-language"
          className="text-sm text-muted-foreground"
        >
          {t("languageLabel")}
        </label>
        <Select
          value={value}
          onValueChange={(next) => void changeLanguage(next)}
          disabled={saving || !languageSettingsLoaded}
        >
          <SelectTrigger id="onboarding-language" className="w-48">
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
      </div>
      {showGetStarted && (
        <Button type="button" size="lg" onClick={onGetStarted}>
          {t("getStarted")}
          <ArrowDown data-icon="inline-end" aria-hidden />
        </Button>
      )}
    </section>
  )
}
