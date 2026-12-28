"use client"

// What the agents' own ways of connecting have in common: a dialog with a form
// that is stored when "Save" is pressed, and the fields of one.

import { useId, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { Copy, Loader2, X } from "lucide-react"
import { toast } from "sonner"

import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { cn, copyTextToClipboard } from "@/lib/utils"

import { useLeave } from "../confirm-dialog"
import { useSaveState } from "../save-row"

/** A way's editor: mounted while it is open, so its form starts from what is
 *  stored. */
export interface WayProps {
  onClose: () => void
}

export function WayDialog({
  title,
  description,
  form,
  problem = null,
  onSave,
  onRemove,
  onClose,
  children,
}: {
  title: string
  description?: ReactNode
  /** What the fields hold: closing asks first once it was changed. */
  form?: unknown
  /** Why the form can't be stored as it is: said once "Save" was tried. */
  problem?: string | null
  /** Left out while there is nothing to save, or when a change is stored as it
   *  is made. */
  onSave?: () => Promise<void>
  /** Takes out what this way stored; left out when there is nothing. */
  onRemove?: () => Promise<void>
  onClose: () => void
  children: ReactNode
}) {
  const t = useTranslations("AcpAgentSettings")
  const { saving, error, run } = useSaveState()
  const [tried, setTried] = useState(false)
  const filled = JSON.stringify(form)
  const [initially] = useState(filled)
  const { leave, question } = useLeave(filled !== initially, onClose)
  const wrong = (tried ? problem : null) ?? error
  const finish = async (work: () => Promise<void>) => {
    if (await run(work)) onClose()
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !saving) leave()
      }}
    >
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {description ? (
            <DialogDescription>{description}</DialogDescription>
          ) : null}
        </DialogHeader>
        <form
          className="grid gap-4"
          onSubmit={(event) => {
            event.preventDefault()
            // One opened from another one's form is inside it for React.
            event.stopPropagation()
            setTried(true)
            if (onSave && !saving && problem === null) void finish(onSave)
          }}
        >
          <fieldset disabled={saving} className="contents">
            {children}
          </fieldset>
          {wrong ? <SettingsError>{wrong}</SettingsError> : null}
          <DialogFooter>
            {onRemove ? (
              <Button
                type="button"
                variant="ghost"
                className="text-destructive hover:text-destructive sm:me-auto"
                disabled={saving}
                onClick={() => void finish(onRemove)}
              >
                {t("ways.remove")}
              </Button>
            ) : null}
            <Button
              type="button"
              variant="outline"
              disabled={saving}
              onClick={leave}
            >
              {onSave ? t("actions.cancel") : t("ways.close")}
            </Button>
            {onSave ? (
              <Button type="submit" disabled={saving}>
                {saving ? (
                  <Loader2
                    className="size-3.5 animate-spin"
                    aria-hidden="true"
                  />
                ) : null}
                {t("saves.save")}
              </Button>
            ) : null}
          </DialogFooter>
        </form>
      </DialogContent>
      {question}
    </Dialog>
  )
}

export function WayField({
  label,
  variable,
  hint,
  children,
}: {
  label: string
  /** The variable it is stored in, for those who know the agent by it. */
  variable?: string
  hint?: ReactNode
  children: (id: string) => ReactNode
}) {
  const id = useId()
  return (
    <div className="grid gap-1.5">
      <Label htmlFor={id} className="flex-wrap gap-x-2 gap-y-0.5">
        {label}
        {variable ? (
          <span className="font-mono text-2xs font-normal text-muted-foreground">
            {variable}
          </span>
        ) : null}
      </Label>
      {children(id)}
      {hint ? (
        <p className="text-xs leading-5 text-muted-foreground">{hint}</p>
      ) : null}
    </div>
  )
}

export function WayText({
  value,
  onChange,
  placeholder,
  disabled,
  ...field
}: Omit<Parameters<typeof WayField>[0], "children"> & {
  value: string
  onChange: (value: string) => void
  placeholder?: string
  disabled?: boolean
}) {
  return (
    <WayField {...field}>
      {(id) => (
        <Input
          id={id}
          value={value}
          onChange={(event) => onChange(event.target.value)}
          placeholder={placeholder}
          disabled={disabled}
          autoComplete="off"
          spellCheck={false}
        />
      )}
    </WayField>
  )
}

/** A key. The stored one is only known by its last characters: left alone, it
 *  is sent back as it came and stays; typing replaces it. */
export function WaySecret({
  value,
  stored,
  onChange,
  placeholder,
  clearable = true,
  ...field
}: Omit<Parameters<typeof WayField>[0], "children"> & {
  value: string
  /** As it may be shown; empty when none is stored. */
  stored: string
  onChange: (value: string) => void
  placeholder?: string
  /** Whether the form can be stored without one. */
  clearable?: boolean
}) {
  const t = useTranslations("AcpAgentSettings")
  const kept = stored !== "" && value === stored
  return (
    <WayField {...field}>
      {(id) => (
        <div className="flex items-center gap-1.5">
          <Input
            id={id}
            type="password"
            value={kept ? "" : value}
            onChange={(event) => onChange(event.target.value || stored)}
            placeholder={
              kept ? t("ways.keepKey", { key: stored }) : placeholder
            }
            autoComplete="off"
            spellCheck={false}
          />
          {kept && clearable ? (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              title={t("ways.clearKey")}
              aria-label={t("ways.clearKey")}
              onClick={() => onChange("")}
            >
              <X className="size-3.5" aria-hidden="true" />
            </Button>
          ) : null}
        </div>
      )}
    </WayField>
  )
}

export interface WayOption {
  value: string
  label: string
}

export interface WayOptionGroup {
  label: string
  options: readonly WayOption[]
}

export function WaySelect({
  value,
  options,
  groups,
  onChange,
  placeholder,
  ...field
}: Omit<Parameters<typeof WayField>[0], "children"> & {
  value: string
  options?: readonly WayOption[]
  groups?: readonly WayOptionGroup[]
  onChange: (value: string) => void
  placeholder?: string
}) {
  const item = (option: WayOption) => (
    <SelectItem key={option.value} value={option.value}>
      {option.label}
    </SelectItem>
  )
  return (
    <WayField {...field}>
      {(id) => (
        <Select value={value} onValueChange={onChange}>
          <SelectTrigger id={id} className="w-full" aria-label={field.label}>
            <SelectValue placeholder={placeholder} />
          </SelectTrigger>
          <SelectContent align="start">
            {options?.map(item)}
            {groups?.map((group) =>
              group.options.length > 0 ? (
                <SelectGroup key={group.label}>
                  <SelectLabel>{group.label}</SelectLabel>
                  {group.options.map(item)}
                </SelectGroup>
              ) : null
            )}
          </SelectContent>
        </Select>
      )}
    </WayField>
  )
}

/** A command to run in a terminal. */
export function CommandLine({
  command,
  hint,
}: {
  command: string
  hint?: ReactNode
}) {
  const t = useTranslations("AcpAgentSettings")
  return (
    <div className="grid gap-1.5">
      {hint ? (
        <p className="text-xs leading-5 text-muted-foreground">{hint}</p>
      ) : null}
      <div className="flex items-center gap-1.5">
        <code
          dir="ltr"
          className="min-w-0 flex-1 overflow-x-auto rounded-md bg-muted px-2 py-1.5 font-mono text-xs whitespace-nowrap"
        >
          {command}
        </code>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          title={t("ways.copyCommand")}
          aria-label={t("ways.copyCommand")}
          onClick={async () => {
            if (await copyTextToClipboard(command)) {
              toast.success(t("ways.commandCopied"))
            }
          }}
        >
          <Copy className="size-3.5" aria-hidden="true" />
        </Button>
      </div>
    </div>
  )
}

/** Values to tick, shown as the agent names them. */
export function WayChips({
  label,
  hint,
  choices,
  picked,
  onToggle,
  name = (choice) => choice,
}: {
  label: string
  hint?: ReactNode
  choices: readonly string[]
  picked: readonly string[]
  onToggle: (choice: string) => void
  name?: (choice: string) => string
}) {
  const id = useId()
  return (
    <div className="grid gap-1.5">
      <span id={id} className="text-sm font-medium">
        {label}
      </span>
      <div role="group" aria-labelledby={id} className="flex flex-wrap gap-1.5">
        {choices.map((choice) => {
          const active = picked.includes(choice)
          return (
            <button
              key={choice}
              type="button"
              aria-pressed={active}
              onClick={() => onToggle(choice)}
              className={cn(
                "rounded-4xl border px-2.5 py-1 text-xs transition-colors",
                active
                  ? "border-primary/40 bg-primary/10 text-foreground"
                  : "border-border text-muted-foreground hover:bg-muted"
              )}
            >
              {name(choice)}
            </button>
          )
        })}
      </div>
      {hint ? (
        <p className="text-xs leading-5 text-muted-foreground">{hint}</p>
      ) : null}
    </div>
  )
}
