"use client"

import { useId } from "react"
import { useTranslations } from "next-intl"

import { Switch } from "@/components/ui/switch"
import { useThemeDecorSettings } from "@/hooks/use-appearance"
import { useReducedMotion } from "@/hooks/use-chat-motion"

/**
 * The two switches of an extension theme that has a scene: whether it is
 * shown, and whether anything of the theme moves. Nothing without such a
 * theme. Where something else decides (the user's background image is in the
 * scene's place, the system asks for less motion), a switch keeps what was
 * chosen and says so.
 */
export function ThemeDecorOptions() {
  const t = useTranslations("AppearanceSettings.themeDecor")
  const {
    themeHasScene,
    themeSceneEnabled,
    setThemeSceneEnabled,
    themeMotion,
    setThemeMotion,
    sceneCovered,
  } = useThemeDecorSettings()
  const reduced = useReducedMotion()
  if (!themeHasScene) return null
  const shown = themeSceneEnabled && !sceneCovered
  return (
    <div className="space-y-3 border-t pt-4">
      <Option
        label={t("scene")}
        description={sceneCovered ? t("sceneCovered") : t("sceneDescription")}
        checked={themeSceneEnabled}
        onCheckedChange={setThemeSceneEnabled}
        disabled={sceneCovered}
      />
      <Option
        label={t("motion")}
        description={
          !shown
            ? t("motionWithoutScene")
            : reduced
              ? t("motionReduced")
              : t("motionDescription")
        }
        checked={themeMotion}
        onCheckedChange={setThemeMotion}
        disabled={!shown || reduced}
      />
    </div>
  )
}

function Option({
  label,
  description,
  ...control
}: {
  label: string
  description: string
  checked: boolean
  onCheckedChange: (on: boolean) => void
  disabled: boolean
}) {
  const id = useId()
  return (
    <div className="flex items-start gap-2">
      <Switch id={id} aria-describedby={`${id}-about`} {...control} />
      <div className="min-w-0 space-y-1">
        <label htmlFor={id} className="block text-xs text-muted-foreground">
          {label}
        </label>
        <p
          id={`${id}-about`}
          className="text-2xs leading-4 text-muted-foreground"
        >
          {description}
        </p>
      </div>
    </div>
  )
}
