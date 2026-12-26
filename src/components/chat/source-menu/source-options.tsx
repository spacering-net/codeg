"use client"

import { useTranslations } from "next-intl"

import { useSourceName } from "@/components/agents/source-picker"
import type { SourceItem } from "@/components/settings/agents/sources/source-view"
import { useRovingFocus } from "@/hooks/use-roving-focus"
import type { AgentInstanceId, SwitchOption } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import { useSourceWords, type SourceWords } from "./source-words"
import { useSourceItems } from "./use-source-items"

export interface SourceRow {
  id: AgentInstanceId
  name: string
  /** How it stands, at the row's end. */
  standing: string
  /** What picking it does, under the name. */
  detail: string | null
  /** Listed, but can't be picked. */
  disabled: boolean
}

/** What the row of one to go on with says, and whether it can be picked. A
 *  provider without an address for the agent never can. */
export function switchChoice(
  words: SourceWords,
  option: SwitchOption | undefined,
  item: SourceItem | null,
  now: number
): Pick<SourceRow, "standing" | "detail" | "disabled"> {
  const isLost = item?.source.no_address === true
  const standing = item ? words.standing(item, now) : ""
  return {
    standing:
      option?.blocked && !isLost
        ? words.out(option.blocked, now, option.until)
        : standing,
    detail: option && !isLost ? words.goesOn(option) : null,
    disabled: isLost || option?.carried === undefined,
  }
}

/** The rows of a list of sources. With `selected` one of them is marked, and
 *  every row leaves room for the mark. */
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
  const marks = selected !== undefined
  const roving = useRovingFocus(
    rows.filter((row) => !row.disabled).map((row) => row.id),
    selected ?? null
  )
  return (
    <div role="group" aria-label={t("label")} {...roving.groupProps}>
      {rows.map((row) => {
        const isSelected = marks && row.id === selected
        return (
          <button
            key={row.id}
            type="button"
            data-slot="source-option"
            data-source={row.id}
            aria-pressed={marks ? isSelected : undefined}
            disabled={row.disabled}
            {...(row.disabled ? {} : roving.itemProps(row.id))}
            onClick={() => onPick(row.id)}
            className={cn(
              "grid w-full items-baseline gap-x-2 rounded-xl px-2.5 text-start transition-colors outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50",
              phone ? "min-h-12 content-center py-2.5" : "py-1.5",
              marks
                ? "grid-cols-[0.75rem_minmax(0,1fr)_auto]"
                : "grid-cols-[minmax(0,1fr)_auto]",
              row.disabled
                ? "cursor-default opacity-55"
                : "cursor-pointer hover:bg-muted active:bg-muted"
            )}
          >
            {marks ? (
              <span
                aria-hidden
                className={cn(
                  "size-2 self-center rounded-full",
                  isSelected && "bg-foreground"
                )}
              />
            ) : null}
            <span className="truncate text-sm font-medium">{row.name}</span>
            <span className="text-xs text-muted-foreground tabular-nums">
              {row.standing}
            </span>
            {row.detail ? (
              <span
                className={cn(
                  "text-xs text-muted-foreground",
                  marks ? "col-start-2 col-end-4" : "col-span-2"
                )}
              >
                {row.detail}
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
  onPick,
  phone,
}: {
  kind: AgentType
  options: readonly SwitchOption[]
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
      ...switchChoice(words, option, item, now),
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
