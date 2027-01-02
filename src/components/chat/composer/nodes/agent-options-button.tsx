"use client"

import { useCallback, useState, type ReactNode } from "react"
import { AlertCircle, ChevronDown, RotateCcw, RotateCw } from "lucide-react"
import { useTranslations } from "next-intl"

import { SessionSettingsPicker } from "@/components/chat/session-settings-picker"
import { StatusLine } from "@/components/settings/agent-options-editor"
import { Button } from "@/components/ui/button"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { getAgentLabel } from "@/lib/custom-agents"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import {
  isModeRow,
  mentionLabel,
  mentionSettings,
  pickOf,
  rowOfSetting,
  type MentionRow,
} from "../agent-mention-options"
import {
  agentPicksOf,
  buildAgentReferenceUri,
  type AgentPicks,
} from "../reference-uri"
import type { ReferenceAttrs } from "../types"
import { useAgentMentionOptions } from "../use-agent-mention-options"

interface AgentOptionsButtonProps {
  agentType: AgentType
  /** What the badge reads as. */
  label: string
  /** The badge's link, which has what is picked. */
  uri: string
  onChange: (next: Pick<ReferenceAttrs, "label" | "uri">) => void
  /** What the badge looks like. */
  children: ReactNode
}

/**
 * A mentioned agent's badge (`children`), which opens what that agent is set to
 * for this one piece of work: all that a conversation of its own can be. What is
 * picked goes into the badge's own link and name, so it is kept wherever those
 * go.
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
  children,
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
  const { rows, picks, defaultOf, loading, error, retry, pick, reset } =
    useAgentMentionOptions({ agentType, uri, open, onPicks: setPicks })

  const settings = mentionSettings(
    rows,
    (row) => pickOf(rows, picks, row) ?? defaultOf(row),
    {
      mode: t("modeLabel"),
      unset: (row) =>
        t(isModeRow(row) ? "mentionModeFollows" : "mentionOptionDefault"),
    }
  )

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
  ) : picks.length > 0 ? (
    <Button
      type="button"
      size={phone ? "sm" : "xs"}
      variant="ghost"
      className="mx-1 mt-1 self-start text-muted-foreground"
      onClick={reset}
    >
      <RotateCcw aria-hidden />
      {t("mentionOptionsReset")}
    </Button>
  ) : null

  const agent = getAgentLabel(agentType)
  return (
    <SessionSettingsPicker
      agentType={agentType}
      settings={settings}
      loadingLabel={null}
      onChange={(target, value) => {
        const row = rowOfSetting(rows, target)
        if (!row) return
        // A switch put back where it was has nothing left to say.
        const isSwitch = settings.some(
          (one) =>
            one.kind === "switch" && rowOfSetting(rows, one.target) === row
        )
        pick(row, isSwitch && value === defaultOf(row) ? null : value)
      }}
      own={{
        title: agent,
        notice,
        onOpenChange: setOpen,
        trigger: (
          <button
            type="button"
            data-agent-options=""
            aria-label={t("mentionOptions", { agent: label })}
            aria-keyshortcuts="Alt+ArrowDown"
            title={t("mentionOptions", { agent: label })}
            className={cn(
              "relative inline-flex max-w-full cursor-pointer items-center rounded-sm text-violet-700 outline-none hover:bg-violet-500/10 focus-visible:ring-2 focus-visible:ring-ring aria-expanded:bg-violet-500/10 dark:text-violet-400",
              // A finger's reach, without the line growing for it.
              phone && "after:absolute after:-inset-x-1 after:-inset-y-2.5"
            )}
          >
            {/* A press is the button's own, whatever of it is pressed: the
                editor leaves buttons alone. */}
            <span className="pointer-events-none inline-flex min-w-0 items-center">
              {children}
              <ChevronDown aria-hidden className="size-3 shrink-0 opacity-70" />
            </span>
          </button>
        ),
      }}
    />
  )
}
