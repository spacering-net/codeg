"use client"

// The rows the agents page is made of: a switch and a list of choices, saved
// as they are changed, and one line of text with a save of its own.

import { useId, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Loader2 } from "lucide-react"

import { SettingRow } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { cn } from "@/lib/utils"

import { OutdatedNotice, useSaveState } from "./save-row"
import { useTextDraft } from "./text-drafts"
import { useAgentPage } from "./use-agents"

export interface SwitchSettingProps {
  title: string
  description?: ReactNode
  checked: boolean
  onChange: (checked: boolean) => void
  disabled?: boolean
  /** Under the row, about the state it is in. */
  children?: ReactNode
}

export function SwitchSetting({
  title,
  description,
  checked,
  onChange,
  disabled,
  children,
}: SwitchSettingProps) {
  const id = useId()
  return (
    <SettingRow
      title={title}
      description={description}
      htmlFor={id}
      control={
        <Switch
          id={id}
          checked={checked}
          onCheckedChange={onChange}
          disabled={disabled}
        />
      }
    >
      {children}
    </SettingRow>
  )
}

// A select's item can't hold an empty value: "not set" goes by this one.
const NOT_SET = "__not_set__"

export interface SelectOption {
  /** Empty: the setting is left out. */
  value: string
  label: string
  disabled?: boolean
}

export interface SelectSettingProps {
  title: string
  description?: ReactNode
  value: string
  options: readonly SelectOption[]
  onChange: (value: string) => void
  disabled?: boolean
  /** Under the row, about the value picked. */
  children?: ReactNode
}

export function SelectSetting({
  title,
  description,
  value,
  options,
  onChange,
  disabled,
  children,
}: SelectSettingProps) {
  const id = useId()
  // A value the file holds and this list doesn't know is still named.
  const known = options.some((option) => option.value === value)
  const shown = known ? options : [...options, { value, label: value }]
  return (
    <SettingRow
      title={title}
      description={description}
      descriptionBelow
      htmlFor={id}
      control={
        <Select
          value={value || NOT_SET}
          onValueChange={(next) => onChange(next === NOT_SET ? "" : next)}
          disabled={disabled}
        >
          <SelectTrigger
            id={id}
            size="sm"
            aria-label={title}
            className="w-60 bg-background"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent align="end">
            {shown.map((option) => (
              <SelectItem
                key={option.value || NOT_SET}
                value={option.value || NOT_SET}
                disabled={option.disabled}
              >
                {option.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      }
    >
      {children}
    </SettingRow>
  )
}

export interface TextSettingProps {
  /** Tells this text from the agent's others. */
  field: string
  title: string
  description?: ReactNode
  stored: string
  write: (text: string) => Promise<void>
  /** Why the text can't be stored as it is. */
  check?: (text: string) => string | null
  placeholder?: string
  disabled?: boolean
  /** A short value: the input is beside the title. */
  short?: boolean
  /** Another input than a plain one (one with a list to pick from). */
  input?: (props: {
    value: string
    onChange: (value: string) => void
    label: string
  }) => ReactNode
}

/** One line of text; "Save" is there once it differs from what is stored. */
export function TextSetting({
  field,
  title,
  description,
  stored,
  write,
  check,
  placeholder,
  disabled,
  short = false,
  input,
}: TextSettingProps) {
  const t = useTranslations("AcpAgentSettings")
  const id = useId()
  const ime = useImeGuard()
  const { agent } = useAgentPage()
  const { text, setText, dirty, outdated, discard, saved } = useTextDraft(
    agent.agent_type,
    field,
    stored
  )
  const { saving, error, run, clear } = useSaveState()
  const problem = dirty && check ? check(text) : null

  const change = (value: string) => {
    setText(value)
    clear()
  }
  const store = async () => {
    if (!dirty || saving || problem) return
    await run(async () => {
      await write(text)
      saved(text)
    })
  }

  const line = (
    <div
      data-field={short || undefined}
      className={cn("flex items-center gap-2", short && "w-60")}
    >
      <div className="min-w-0 flex-1">
        {input ? (
          input({ value: text, onChange: change, label: title })
        ) : (
          <Input
            id={id}
            value={text}
            placeholder={placeholder}
            disabled={disabled}
            className={cn("bg-background", short && "h-8")}
            onChange={(event) => change(event.target.value)}
            {...ime.props}
            onKeyDown={(event) => {
              if (ime.isComposing(event) || event.key !== "Enter") return
              event.preventDefault()
              void store()
            }}
          />
        )}
      </div>
      {dirty || saving ? (
        <Button
          type="button"
          size="sm"
          disabled={saving || problem !== null}
          onClick={() => void store()}
        >
          {saving ? (
            <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
          ) : null}
          {t("saves.save")}
        </Button>
      ) : null}
    </div>
  )

  return (
    <SettingRow
      title={title}
      description={description}
      descriptionBelow
      htmlFor={input ? undefined : id}
      control={short ? line : undefined}
    >
      {short ? null : line}
      {outdated && !saving ? (
        <OutdatedNotice
          onLoad={() => {
            clear()
            discard()
          }}
        />
      ) : null}
      {(problem ?? error) ? (
        <SettingsError>{problem ?? error}</SettingsError>
      ) : null}
    </SettingRow>
  )
}
