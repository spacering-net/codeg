"use client"

import { Check } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  TintedSourceIcon,
  useSourceName,
} from "@/components/agents/source-picker"
import type { SourceItem } from "@/components/settings/agents/sources/source-view"
import { useRovingFocus } from "@/hooks/use-roving-focus"
import type { AgentInstanceId, SwitchOption } from "@/lib/agent-contract"
import { outCause } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import { useSourceWords, type SourceWords } from "./source-words"
import { useSourceItems } from "./use-source-items"

export interface SourceRow {
  id: AgentInstanceId
  name: string
  /** The colour the user gave it, for its icon. */
  color?: string | null
  /** How it stands, at the row's end. */
  standing: string
  /** What picking it does, under the name. */
  detail: string | null
  /** Listed, but can't be picked. */
  disabled: boolean
  /** Can't be picked yet: what picking it does is still being asked. */
  asking?: boolean
}

/**
 * The columns every line of the panel stands in: icon, text, what is at the
 * end. The panel's title starts where the icons do.
 */
export function menuRow(phone: boolean): string {
  return cn(
    "grid w-full grid-cols-[1rem_minmax(0,1fr)_auto] items-center gap-x-3 rounded-xl px-3 text-start text-sm leading-5 transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50",
    phone ? "min-h-12 py-2.5" : "min-h-9 py-1.5"
  )
}

/** What the row of one to go on with says, and whether it can be picked. A
 *  provider without an address for the agent never can, nor one of which
 *  nothing is read yet, what it costs included. `keepAll` as in
 *  `SourceWords.goesOn`. */
export function switchChoice(
  words: SourceWords,
  option: SwitchOption | undefined,
  item: SourceItem | null,
  now: number,
  keepAll = false
): Pick<SourceRow, "standing" | "detail" | "disabled"> {
  const isLost = item?.source.no_address === true
  const standing = item ? words.standing(item, now) : ""
  return {
    standing:
      option?.blocked && !isLost
        ? words.out(
            outCause(option.blocked, item?.source ?? null),
            now,
            option.until
          )
        : standing,
    detail: option && !isLost ? words.goesOn(option, keepAll) : null,
    disabled: item === null || isLost || option?.carried === undefined,
  }
}

/** The rows of a list of sources. With `selected` one of them is ticked, and
 *  every row leaves room for the tick. */
export function SourceRows({
  rows,
  selected,
  onPick,
  phone = false,
}: {
  rows: readonly SourceRow[]
  selected?: AgentInstanceId | null
  onPick: (id: AgentInstanceId) => void
  phone?: boolean
}) {
  const t = useTranslations("Sources.picker")
  const ticks = selected !== undefined
  const roving = useRovingFocus(
    rows.filter((row) => !row.disabled).map((row) => row.id),
    selected ?? null
  )
  return (
    <div role="group" aria-label={t("label")} {...roving.groupProps}>
      {rows.map((row) => {
        const isSelected = ticks && row.id === selected
        const isOut = row.disabled && !row.asking
        // Why it can't be picked is a sentence, and has the line under the
        // name; the row's end is for a word or two.
        const under = row.detail ?? (isOut ? row.standing : null)
        const atEnd = under === row.standing ? "" : row.standing
        return (
          <button
            key={row.id}
            type="button"
            data-slot="source-option"
            data-source={row.id}
            aria-pressed={ticks ? isSelected : undefined}
            disabled={row.disabled}
            {...(row.disabled ? {} : roving.itemProps(row.id))}
            onClick={() => onPick(row.id)}
            className={cn(
              menuRow(phone),
              row.disabled
                ? "cursor-default"
                : "cursor-pointer hover:bg-muted active:bg-muted"
            )}
          >
            <TintedSourceIcon
              color={row.color}
              className={cn(
                "size-4 text-muted-foreground",
                isOut && "opacity-50"
              )}
            />
            <span
              className={cn(
                "truncate font-medium",
                isOut && "text-muted-foreground"
              )}
            >
              {row.name}
            </span>
            <span className="flex items-center gap-2">
              <span
                className="max-w-44 truncate text-xs text-muted-foreground tabular-nums"
                title={atEnd || undefined}
              >
                {atEnd}
              </span>
              {ticks ? (
                <Check
                  aria-hidden
                  className={cn("size-4 shrink-0", !isSelected && "invisible")}
                />
              ) : null}
            </span>
            {under ? (
              <span className="col-span-2 col-start-2 text-xs leading-5 text-muted-foreground">
                {under}
              </span>
            ) : null}
          </button>
        )
      })}
    </div>
  )
}

/** What a conversation could go on with, each with how it stands and what
 *  becomes of the conversation there. */
export function SourceOptions({
  kind,
  options,
  keepAll,
  onPick,
  phone,
}: {
  kind: AgentType
  options: readonly SwitchOption[]
  /** All of the conversation is to go along where it can. */
  keepAll?: boolean
  onPick: (option: SwitchOption) => void
  phone?: boolean
}) {
  const { items, now } = useSourceItems(kind)
  const words = useSourceWords(kind)
  const nameOf = useSourceName()
  const rows = options.map((option): SourceRow => {
    const { instance: id } = option
    const item = items.find(({ source }) => source.id === id) ?? null
    return {
      id,
      name: item?.name ?? nameOf(id),
      color: item?.source.color,
      ...switchChoice(words, option, item, now, keepAll),
    }
  })
  return (
    <SourceRows
      rows={rows}
      phone={phone}
      onPick={(id) => {
        const option = options.find(({ instance }) => instance === id)
        if (option) onPick(option)
      }}
    />
  )
}
