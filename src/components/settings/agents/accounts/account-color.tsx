"use client"

import { Check } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  TAG_COLOR_PRESETS,
  TAG_COLOR_STRONG_COUNT,
} from "@/lib/conversation-tags"
import { cn } from "@/lib/utils"

const STRONG_TAG_COLORS = TAG_COLOR_PRESETS.slice(0, TAG_COLOR_STRONG_COUNT)

/** The colours an account can take: the strong tag swatches. */
export const ACCOUNT_COLORS: readonly string[] = STRONG_TAG_COLORS

/** The first colour no other account of the kind has, if any is left. */
export function freeAccountColor(
  taken: readonly (string | null)[]
): string | null {
  return ACCOUNT_COLORS.find((color) => !taken.includes(color)) ?? null
}

/** An account's colour as a dot; a dashed ring when it has none. */
export function AccountColorDot({
  color,
  className,
}: {
  color: string | null
  className?: string
}) {
  return (
    <span
      aria-hidden
      className={cn(
        "inline-block size-2.5 shrink-0 rounded-full",
        !color && "border border-dashed border-muted-foreground/60",
        className
      )}
      style={color ? { backgroundColor: color } : undefined}
    />
  )
}

/** "No colour", then the swatches; the chosen one is checked. */
export function AccountColorPicker({
  value,
  onChange,
  disabled = false,
  labelledBy,
}: {
  value: string | null
  onChange: (color: string | null) => void
  disabled?: boolean
  /** The id of the label naming the group. */
  labelledBy?: string
}) {
  const t = useTranslations("AgentAccounts")
  const swatch = cn(
    "flex size-6 cursor-pointer items-center justify-center rounded-full border border-black/10 outline-none dark:border-white/15",
    "transition-transform duration-100 hover:scale-110 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background",
    "disabled:cursor-not-allowed disabled:opacity-50"
  )
  const ring = "ring-2 ring-foreground/70 ring-offset-1 ring-offset-background"
  return (
    <div
      role="radiogroup"
      aria-labelledby={labelledBy}
      className="flex flex-wrap items-center gap-1.5"
    >
      <button
        type="button"
        role="radio"
        aria-checked={value === null}
        aria-label={t("color.none")}
        title={t("color.none")}
        disabled={disabled}
        onClick={() => onChange(null)}
        className={cn(
          swatch,
          "border-dashed border-muted-foreground/60",
          value === null && ring
        )}
      />
      {ACCOUNT_COLORS.map((color) => {
        const active = color === value
        return (
          <button
            key={color}
            type="button"
            role="radio"
            aria-checked={active}
            aria-label={color}
            title={color}
            disabled={disabled}
            onClick={() => onChange(color)}
            className={cn(swatch, active && ring)}
            style={{ backgroundColor: color }}
          >
            {active ? (
              <Check aria-hidden className="size-3.5 text-white" />
            ) : null}
          </button>
        )
      })}
    </div>
  )
}
