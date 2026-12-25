"use client"

import { useMemo } from "react"
import { useTranslations } from "next-intl"

import { AccountColorDot } from "@/components/settings/agents/accounts/account-color"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { AgentInstanceId } from "@/lib/agent-contract"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"

import {
  instanceChoices,
  type InstanceChoice,
  type InstanceChoices,
} from "./instance-choices"
import { useAgentInstances } from "./use-agent-instances"

/** As wide as the option controls beside it (`OPTION_CONTROL_CLASS`). */
const INSTANCE_CONTROL_CLASS = "w-40 shrink-0 bg-background sm:w-56"

/**
 * The accounts a picker offers for `kind` holding `value` (absent: the
 * default account). `shown` is false for no kind, before the accounts are
 * read, and while the kind has a single account: the picker is then as it
 * was before there were accounts.
 */
export function useAgentInstanceChoices(
  kind: AgentType | null,
  value: AgentInstanceId | null | undefined
): InstanceChoices {
  const { instances } = useAgentInstances()
  return useMemo(
    () =>
      kind === null
        ? { options: [], selected: "", shown: false }
        : instanceChoices(kind, instances, value),
    [instances, kind, value]
  )
}

/** An account's colour and name — "Removed account" for one gone. */
export function AgentInstanceLabel({
  choice,
  className,
}: {
  choice: InstanceChoice
  className?: string
}) {
  const t = useTranslations("AgentInstancePicker")
  return (
    <span className={cn("flex min-w-0 items-center gap-2", className)}>
      <AccountColorDot color={choice.removed ? null : choice.color} />
      <span
        className={cn("truncate", choice.removed && "text-muted-foreground")}
      >
        {choice.removed ? t("removed") : choice.name}
      </span>
    </span>
  )
}

export interface AgentInstanceSelectProps {
  kind: AgentType | null
  /** The account held: `kind@slug`, or the bare kind / absent for the
   *  default one. */
  value: AgentInstanceId | null | undefined
  /** The account picked: `kind@slug`, or the bare kind for the default. */
  onChange: (instance: AgentInstanceId) => void
  disabled?: boolean
  size?: "sm" | "default"
  className?: string
}

/**
 * Which of an agent's accounts to run on, next to the agent's own picker:
 * each by its colour and name, the default one marked as the Accounts
 * section marks it. Renders nothing while the agent has a single account.
 */
export function AgentInstanceSelect({
  kind,
  value,
  onChange,
  disabled,
  size = "sm",
  className,
}: AgentInstanceSelectProps) {
  const t = useTranslations("AgentInstancePicker")
  const ta = useTranslations("AgentAccounts")
  const choices = useAgentInstanceChoices(kind, value)
  if (kind === null || !choices.shown) return null
  const held =
    choices.options.find((choice) => choice.id === choices.selected) ?? null
  return (
    <Select
      value={choices.selected}
      onValueChange={(next) => {
        if (next !== choices.selected) onChange(next)
      }}
      disabled={disabled}
    >
      <SelectTrigger
        size={size}
        className={cn(INSTANCE_CONTROL_CLASS, className)}
        aria-label={t("label")}
        data-agent-instance-select={kind}
      >
        <SelectValue>
          {held ? <AgentInstanceLabel choice={held} /> : undefined}
        </SelectValue>
      </SelectTrigger>
      <SelectContent position="popper" align="end">
        {choices.options.map((choice) => (
          <SelectItem
            key={choice.id}
            value={choice.id}
            disabled={choice.removed || choice.off}
            textValue={choice.removed ? t("removed") : choice.name}
            badge={
              choice.isDefault
                ? ta("badge.default")
                : choice.off
                  ? ta("badge.off")
                  : null
            }
            data-agent-instance-option={choice.id}
          >
            <AgentInstanceLabel choice={choice} />
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
