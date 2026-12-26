"use client"

import { useCallback, useMemo } from "react"
import { useTranslations } from "next-intl"

import {
  Select,
  SelectContent,
  SelectItem,
  SelectSeparator,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { getAgentLabel } from "@/lib/custom-agents"
import { sourceLabel, sourceLabelOf } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"
import { useSources } from "@/stores/sources-store"

import {
  canPick,
  sourceChoices,
  type SourceChoice,
  type SourceChoices,
} from "./source-choices"
import { SourceColorDot } from "./source-color"

/** As wide as the option controls beside it (`OPTION_CONTROL_CLASS`). */
const SOURCE_CONTROL_CLASS = "w-40 shrink-0 bg-background sm:w-56"

/** The select's value for "by the rules"; no source's id starts with `@`. */
const AUTOMATIC = "@automatic"

/** Names a source by its id, wherever it is: listed, removed or unknown. */
export function useSourceName(): (id: AgentInstanceId) => string {
  const t = useTranslations("Sources.label")
  const { kinds } = useSources()
  return useCallback((id) => sourceLabelOf(kinds, id, t), [kinds, t])
}

/**
 * What a form offers for `kind` holding `value` (`null`: by the rules).
 * `shown` is false for no kind, before the sources are read, and while the
 * kind has one source or none: there is nothing to choose then.
 */
export function useSourceChoices(
  kind: AgentType | null,
  value: AgentInstanceId | null | undefined
): SourceChoices {
  const t = useTranslations("Sources.label")
  const { current } = useSources(kind)
  return useMemo(
    () =>
      sourceChoices(current, value, (source) =>
        sourceLabel(source, getAgentLabel(kind ?? ""), t)
      ),
    [current, kind, value, t]
  )
}

/** A source's name, after its colour when it has one. */
export function SourceName({
  name,
  color,
  className,
}: {
  name: string
  color?: string | null
  className?: string
}) {
  return (
    <span className={cn("flex min-w-0 items-center gap-2", className)}>
      {color ? <SourceColorDot color={color} /> : null}
      <span className="truncate">{name}</span>
    </span>
  )
}

/** Why a held one can't be picked, as a chip after its name. */
export function useSourceBadge(): (choice: SourceChoice) => string | null {
  const t = useTranslations("Sources.picker")
  return useCallback(
    (choice) => (choice.removed ? t("removed") : choice.off ? t("off") : null),
    [t]
  )
}

export interface SourceSelectProps {
  kind: AgentType | null
  /** The source fixed; `null` or absent: picked by the rules. */
  value: AgentInstanceId | null | undefined
  /** A source, or `null` for "Automatic". */
  onChange: (source: AgentInstanceId | null) => void
  disabled?: boolean
  size?: "sm" | "default"
  className?: string
}

/**
 * Which of an agent's sources to run on, next to the agent's own picker:
 * "Automatic" first, then each source by its name. Renders nothing while the
 * agent has one source or none.
 */
export function SourceSelect({
  kind,
  value,
  onChange,
  disabled,
  size = "sm",
  className,
}: SourceSelectProps) {
  const t = useTranslations("Sources.picker")
  const choices = useSourceChoices(kind, value)
  const badge = useSourceBadge()
  if (kind === null || !choices.shown) return null
  const held = choices.options.find((choice) => choice.id === choices.selected)
  const selected = choices.selected ?? AUTOMATIC
  return (
    <Select
      value={selected}
      onValueChange={(next) => {
        if (next !== selected) onChange(next === AUTOMATIC ? null : next)
      }}
      disabled={disabled}
    >
      <SelectTrigger
        size={size}
        className={cn(SOURCE_CONTROL_CLASS, className)}
        aria-label={t("label")}
        data-source-select={kind}
      >
        <SelectValue>
          {held ? (
            <SourceName
              name={held.name}
              color={held.color}
              className={cn(held.removed && "text-muted-foreground")}
            />
          ) : (
            <span className="truncate">{t("automatic")}</span>
          )}
        </SelectValue>
      </SelectTrigger>
      <SelectContent position="popper" align="end">
        <SelectItem value={AUTOMATIC} data-source-option="">
          {t("automatic")}
        </SelectItem>
        <SelectSeparator />
        {choices.options.map((choice) => (
          <SelectItem
            key={choice.id}
            value={choice.id}
            disabled={!canPick(choice)}
            textValue={choice.name}
            badge={badge(choice)}
            data-source-option={choice.id}
          >
            <SourceName name={choice.name} color={choice.color} />
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
