"use client"

import type { CSSProperties } from "react"
import { Check } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  FOLDER_THEME_COLOR_INHERIT,
  normalizeFolderThemeColor,
  THEME_COLORS,
  THEME_COLOR_PREVIEW,
  THEME_COLOR_TITLE,
  type ThemeColor,
} from "@/lib/theme-presets"
import { cn } from "@/lib/utils"

import { SourceIcon } from "./source-icon"

/** The theme has five greys, which look the same as a dot or an icon. */
const GREY = "neutral"
const OTHER_GREYS: ReadonlySet<ThemeColor> = new Set([
  "zinc",
  "slate",
  "stone",
  "gray",
] as const)

/** The theme's colours a source can have. */
const SOURCE_COLORS = THEME_COLORS.filter((color) => !OTHER_GREYS.has(color))

/** The colour a source has; `null`: none, or nothing known. */
function sourceColorOf(color: string | null | undefined): ThemeColor | null {
  const known = normalizeFolderThemeColor(color)
  if (known === FOLDER_THEME_COLOR_INHERIT) return null
  return OTHER_GREYS.has(known) ? GREY : known
}

/** What makes a mark's `currentColor` a theme colour as its swatch has it. The
 *  grey is near-black, which a dark surface swallows: there it is as light as
 *  the theme has it. */
function tint(color: ThemeColor): { className: string; style: CSSProperties } {
  const swatch = THEME_COLOR_PREVIEW[color]
  return {
    className: "text-(--source-tint) dark:text-(--source-tint-dark)",
    style: {
      "--source-tint": swatch,
      "--source-tint-dark":
        color === GREY ? THEME_COLOR_TITLE[color].dark : swatch,
    } as CSSProperties,
  }
}

/** The icon of a source in its colour, or as `className` has it. */
export function TintedSourceIcon({
  color,
  className,
}: {
  color: string | null | undefined
  className?: string
}) {
  const known = sourceColorOf(color)
  const tinted = known && tint(known)
  return (
    <SourceIcon
      aria-hidden
      className={cn(className, tinted?.className)}
      style={tinted?.style}
    />
  )
}

/** A source's colour as a dot; nothing when it has none. */
export function SourceColorDot({
  color,
}: {
  color: string | null | undefined
}) {
  const known = sourceColorOf(color)
  if (!known) return null
  const { className, style } = tint(known)
  return (
    <span
      aria-hidden
      className={cn("size-2.5 shrink-0 rounded-full bg-current", className)}
      style={style}
    />
  )
}

/** "No colour", then the theme's; the chosen one is checked. */
export function SourceColorPicker({
  value,
  onChange,
  disabled = false,
  labelledBy,
}: {
  value: string | null
  onChange: (color: ThemeColor | null) => void
  disabled?: boolean
  /** The id of the label naming the group. */
  labelledBy?: string
}) {
  const t = useTranslations("Sources.color")
  const tColor = useTranslations("AppearanceSettings.themeColor.options")
  const chosen = sourceColorOf(value)
  const option = (color: ThemeColor | null) => {
    const name = color ? tColor(color) : t("none")
    const active = color === chosen
    const tinted = color && tint(color)
    return (
      <button
        key={color ?? "none"}
        type="button"
        role="radio"
        aria-checked={active}
        aria-label={name}
        title={name}
        disabled={disabled}
        onClick={() => onChange(color)}
        className={cn(
          "flex size-6 cursor-pointer items-center justify-center rounded-full outline-none sm:size-5",
          "transition-transform duration-100 hover:scale-110 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background",
          "disabled:cursor-not-allowed disabled:opacity-50",
          tinted
            ? ["bg-current", tinted.className]
            : "border border-dashed border-muted-foreground/60",
          active &&
            "ring-2 ring-foreground/70 ring-offset-1 ring-offset-background"
        )}
        style={tinted?.style}
      >
        {active && color ? (
          <Check aria-hidden className="size-3.5 text-background" />
        ) : null}
      </button>
    )
  }
  return (
    <div
      role="radiogroup"
      aria-labelledby={labelledBy}
      className="flex flex-wrap items-center gap-1.5"
    >
      {[null, ...SOURCE_COLORS].map(option)}
    </div>
  )
}
