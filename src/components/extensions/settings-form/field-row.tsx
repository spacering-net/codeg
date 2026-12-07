"use client"

/**
 * One non-secret setting: its label, the control for its type (text, text
 * area, number, switch, choice), its description, the allowed range, and the
 * problems found in it.
 */

import { useId, type ReactNode } from "react"
import { useTranslations } from "next-intl"

import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"
import type { SettingField } from "@/lib/extensions/types.gen"

import { fieldControl, valueText, type FieldDraft } from "./form-model"

export interface FieldRowProps {
  field: SettingField
  draft: FieldDraft | undefined
  /** The field's texts, already in the current language. */
  title: string
  description?: string
  placeholder?: string
  /** `enum` labels in `enum` order, already in the current language. */
  choiceTitles: string[]
  disabled: boolean
  problems: string[]
  onChange: (draft: FieldDraft) => void
}

export function FieldRow({
  field,
  draft,
  title,
  description,
  placeholder,
  choiceTitles,
  disabled,
  problems,
  onChange,
}: FieldRowProps) {
  const t = useTranslations("extensions.U4")
  const id = useId()
  const hintId = `${id}-hint`
  const invalid = problems.length > 0
  const control = fieldControl(field)
  const min = typeof field.min === "number" ? field.min : null
  const max = typeof field.max === "number" ? field.max : null
  // "1–60", "At least 1", "At most 60", or nothing.
  const range =
    control !== "number"
      ? null
      : min !== null && max !== null
        ? t("range.between", { min: String(min), max: String(max) })
        : min !== null
          ? t("range.atLeast", { min: String(min) })
          : max !== null
            ? t("range.atMost", { max: String(max) })
            : null
  const hasHint = Boolean(description) || Boolean(range) || invalid

  const label = (
    <Label htmlFor={id} className="min-w-0 flex-wrap gap-1 leading-5">
      <span className="min-w-0 break-words">{title}</span>
      {field.required && (
        <span aria-hidden="true" className="text-destructive">
          *
        </span>
      )}
    </Label>
  )

  const hints = hasHint ? (
    <div id={hintId} className="space-y-0.5">
      {description && (
        <p className="text-xs break-words text-muted-foreground">
          {description}
        </p>
      )}
      {range && <p className="text-xs text-muted-foreground">{range}</p>}
      {problems.map((problem, index) => (
        <p key={index} className="text-xs text-destructive">
          {problem}
        </p>
      ))}
    </div>
  ) : null

  if (control === "boolean") {
    const checked = draft?.kind === "boolean" ? draft.checked : false
    return (
      <div className="flex min-w-0 items-start gap-3">
        <div className="min-w-0 flex-1 space-y-1">
          {label}
          {hints}
        </div>
        <Switch
          id={id}
          checked={checked}
          disabled={disabled}
          aria-invalid={invalid || undefined}
          aria-describedby={hasHint ? hintId : undefined}
          onCheckedChange={(next) =>
            onChange({ kind: "boolean", checked: next })
          }
        />
      </div>
    )
  }

  let input: ReactNode
  if (control === "choice") {
    const options = field.enum ?? []
    const choice = draft?.kind === "choice" ? draft.choice : ""
    const chosen = choice === "" ? undefined : choiceTitles[Number(choice)]
    input = (
      <Select
        value={choice}
        disabled={disabled}
        onValueChange={(next) => onChange({ kind: "choice", choice: next })}
      >
        <SelectTrigger
          id={id}
          className="w-full max-w-sm min-w-0"
          aria-invalid={invalid || undefined}
          aria-describedby={hasHint ? hintId : undefined}
        >
          <SelectValue placeholder={placeholder || t("choose")}>
            {chosen}
          </SelectValue>
        </SelectTrigger>
        <SelectContent>
          {options.map((option, index) => (
            <SelectItem key={index} value={String(index)}>
              {choiceTitles[index] || valueText(option)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    )
  } else {
    const text = draft?.kind === "text" ? draft.text : ""
    const common = {
      id,
      value: text,
      disabled,
      placeholder,
      "aria-invalid": invalid || undefined,
      "aria-describedby": hasHint ? hintId : undefined,
    }
    if (control === "multiline") {
      input = (
        <Textarea
          {...common}
          rows={4}
          className="min-h-20 font-mono text-xs md:text-xs"
          onChange={(event) =>
            onChange({ kind: "text", text: event.target.value })
          }
        />
      )
    } else if (control === "number") {
      input = (
        <Input
          {...common}
          type="text"
          inputMode={field.type === "integer" ? "numeric" : "decimal"}
          autoComplete="off"
          className="w-40 max-w-full"
          onChange={(event) =>
            onChange({ kind: "text", text: event.target.value })
          }
        />
      )
    } else {
      input = (
        <Input
          {...common}
          type="text"
          autoComplete="off"
          onChange={(event) =>
            onChange({ kind: "text", text: event.target.value })
          }
        />
      )
    }
  }

  return (
    <div className="min-w-0 space-y-1.5">
      {label}
      {input}
      {hints}
    </div>
  )
}
