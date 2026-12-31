"use client"

import { useCallback, useState } from "react"
import { AlertCircle, ChevronDown, RotateCw } from "lucide-react"
import { useTranslations } from "next-intl"

import { SessionSettingsPicker } from "@/components/chat/session-settings-picker"
import {
  findModelRow,
  optionValueLabel,
  StatusLine,
} from "@/components/settings/agent-options-editor"
import { Button } from "@/components/ui/button"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { getAgentLabel } from "@/lib/custom-agents"
import { modelEffortRanges } from "@/lib/model-effort-range"
import {
  SESSION_SETTING_SEARCH_THRESHOLD,
  type SessionChoiceSetting,
} from "@/lib/session-settings"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import { mentionLabel, pickOf, type MentionRow } from "../agent-mention-options"
import {
  agentPicksOf,
  buildAgentReferenceUri,
  type AgentPicks,
} from "../reference-uri"
import type { ReferenceAttrs } from "../types"
import { useAgentMentionOptions } from "../use-agent-mention-options"

/** The value of a row's first item: nothing picked. No option has it. */
const DEFAULT = ""

interface AgentOptionsButtonProps {
  agentType: AgentType
  /** What the badge reads as. */
  label: string
  /** The badge's link, which has what is picked. */
  uri: string
  onChange: (next: Pick<ReferenceAttrs, "label" | "uri">) => void
}

/**
 * The arrow at the end of a mentioned agent's badge: its model, how hard it
 * thinks and its speed, for this one piece of work. What is picked goes into
 * the badge's own link and name, so it is kept wherever those go.
 *
 * The panel is the composer's settings panel (`SessionSettingsPicker`), a sheet
 * on the phone: a list opening as a layer of its own over a popover would lose
 * the selection on WebKit.
 */
export function AgentOptionsButton({
  agentType,
  label,
  uri,
  onChange,
}: AgentOptionsButtonProps) {
  const t = useTranslations("Folder.chat.messageInput")
  const tOptions = useTranslations("AcpAgentSettings.multiAgent")
  const phone = useMobileUi()
  const [open, setOpen] = useState(false)
  const on = tOptions("booleanOn")
  const off = tOptions("booleanOff")

  const setPicks = useCallback(
    (picks: AgentPicks, rows: readonly MentionRow[]) =>
      onChange({
        uri: buildAgentReferenceUri(agentType, picks),
        label: mentionLabel(label, agentPicksOf(uri), rows, picks, { on, off }),
      }),
    [agentType, label, off, on, onChange, uri]
  )
  const { rows, picks, defaultOf, loading, error, retry, pick } =
    useAgentMentionOptions({ agentType, uri, open, onPicks: setPicks })

  const model = findModelRow(rows)
  const levels = rows.find((row) => row.option.category === "thought_level")
  const settings = rows.map((row): SessionChoiceSetting => {
    const { option } = row
    const nameOf = (value: string) =>
      optionValueLabel(row, value, { on, off }) ?? value
    const own = defaultOf(row)
    const defaultName =
      own === null
        ? t("mentionOptionDefault")
        : tOptions("defaultOptionLabel", { value: nameOf(own) })
    const groups =
      row.kind === "select"
        ? row.groups
        : [
            {
              key: "__toggle__",
              name: null,
              options: [
                { value: "true", name: on },
                { value: "false", name: off },
              ],
            },
          ]
    const picked = pickOf(rows, picks, row)
    const count = groups.reduce((sum, group) => sum + group.options.length, 0)
    return {
      key: row.id,
      target: { type: "config", configId: row.id },
      title: option.name,
      description: option.description ?? null,
      summary: null,
      kind: "list",
      isModel: row === model,
      currentValue: picked ?? DEFAULT,
      currentLabel: picked === null ? defaultName : nameOf(picked),
      currentDescription: null,
      groups: [
        {
          key: "__default__",
          name: null,
          options: [{ value: DEFAULT, name: defaultName }],
        },
        ...groups,
      ],
      recommendedValue: option.recommended_value ?? null,
      searchable: count > SESSION_SETTING_SEARCH_THRESHOLD,
      effortRanges:
        row === model
          ? modelEffortRanges(option, levels?.option ?? null)
          : null,
    }
  })

  const notice = error ? (
    <div className="px-2 py-1.5">
      <StatusLine
        tone="error"
        icon={<AlertCircle className="size-3.5" aria-hidden />}
        action={
          <Button type="button" size="xs" variant="outline" onClick={retry}>
            <RotateCw aria-hidden />
            {tOptions("retry")}
          </Button>
        }
      >
        {tOptions("probeFailed", { detail: error })}
      </StatusLine>
    </div>
  ) : loading ? (
    <p role="status" className="px-2 py-1 text-xs text-muted-foreground">
      {t("loadingSettings")}
    </p>
  ) : null

  const agent = getAgentLabel(agentType)
  return (
    <SessionSettingsPicker
      agentType={agentType}
      settings={settings}
      loadingLabel={null}
      onChange={(target, value) => {
        const row =
          target.type === "config"
            ? rows.find((one) => one.id === target.configId)
            : undefined
        if (row) pick(row, value === DEFAULT ? null : value)
      }}
      own={{
        title: agent,
        notice,
        onOpenChange: setOpen,
        trigger: (
          <button
            type="button"
            data-agent-options=""
            aria-label={t("mentionOptions", { agent })}
            aria-keyshortcuts="Alt+ArrowDown"
            title={t("mentionOptions", { agent })}
            className={cn(
              "relative inline-flex size-4 shrink-0 cursor-pointer items-center justify-center rounded-sm text-violet-700 opacity-70 outline-none hover:opacity-100 focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-ring aria-expanded:opacity-100 dark:text-violet-400",
              // A finger's reach, without the line growing for it.
              phone && "after:absolute after:-inset-x-1.5 after:-inset-y-2.5"
            )}
          >
            {/* A press on the arrow is the button's: the editor leaves those
                alone. */}
            <ChevronDown aria-hidden className="pointer-events-none size-3" />
          </button>
        ),
      }}
    />
  )
}
