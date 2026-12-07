"use client"

/**
 * A `secret: true` setting (plan §8.2 "设置密钥"): shown only as "set" or
 * "not set", never echoed. "Set…" asks for a value in a dialog and hands it
 * straight to `onSet`; the typed text lives only in the dialog's own state,
 * which is dropped when the dialog closes.
 */

import { useId, useState, type FormEvent } from "react"
import { useTranslations } from "next-intl"
import { KeyRound } from "lucide-react"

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
import { Textarea } from "@/components/ui/textarea"
import { cn } from "@/lib/utils"

export interface SecretFieldProps {
  /** The field's title, already in the current language. */
  title: string
  description?: string
  placeholder?: string
  required: boolean
  /** A multi-line secret (a key file, a certificate): typed into a text area
   *  so line breaks survive. */
  multiline: boolean
  /** Whether the backend holds a value. */
  isSet: boolean
  /** A write is in progress somewhere in the form. */
  disabled: boolean
  /** Problems to show under the field. */
  problems: string[]
  /** Writes the value; resolves `null` on success, or the error text. */
  onSet: (value: string) => Promise<string | null>
  /** Clears the value. */
  onClear: () => void
}

export function SecretField({
  title,
  description,
  placeholder,
  required,
  multiline,
  isSet,
  disabled,
  problems,
  onSet,
  onClear,
}: SecretFieldProps) {
  const t = useTranslations("extensions.U4")
  const labelId = useId()
  const [dialogOpen, setDialogOpen] = useState(false)

  return (
    <div className="min-w-0 space-y-1.5">
      <div
        id={labelId}
        className="flex min-w-0 flex-wrap items-center gap-1.5 text-sm font-medium"
      >
        <span className="min-w-0 break-words">{title}</span>
        {required && (
          <span aria-hidden="true" className="text-destructive">
            *
          </span>
        )}
        <span className="inline-flex items-center gap-1 rounded-md bg-muted px-1.5 py-0.5 text-[11px] font-normal text-muted-foreground">
          <KeyRound aria-hidden="true" className="size-3" />
          {t("secret.badge")}
        </span>
      </div>
      <div
        className="flex min-w-0 flex-wrap items-center gap-2"
        role="group"
        aria-labelledby={labelId}
      >
        <span
          className={cn(
            "text-xs",
            isSet ? "text-foreground" : "text-muted-foreground"
          )}
        >
          {isSet ? t("secret.set") : t("secret.notSet")}
        </span>
        <Button
          type="button"
          variant="outline"
          size="xs"
          disabled={disabled}
          aria-label={t("secret.setLabel", { title })}
          onClick={() => setDialogOpen(true)}
        >
          {isSet ? t("secret.replace") : t("secret.setAction")}
        </Button>
        {isSet && (
          <Button
            type="button"
            variant="ghost"
            size="xs"
            disabled={disabled}
            aria-label={t("secret.clearLabel", { title })}
            onClick={onClear}
          >
            {t("secret.clear")}
          </Button>
        )}
      </div>
      {description && (
        <p className="text-xs break-words text-muted-foreground">
          {description}
        </p>
      )}
      {problems.map((problem, index) => (
        <p key={index} className="text-xs text-destructive">
          {problem}
        </p>
      ))}
      <Dialog open={dialogOpen} onOpenChange={setDialogOpen}>
        {dialogOpen && (
          <SecretDialogContent
            title={title}
            placeholder={placeholder}
            multiline={multiline}
            onSet={onSet}
            onDone={() => setDialogOpen(false)}
          />
        )}
      </Dialog>
    </div>
  )
}

function SecretDialogContent({
  title,
  placeholder,
  multiline,
  onSet,
  onDone,
}: {
  title: string
  placeholder?: string
  multiline: boolean
  onSet: (value: string) => Promise<string | null>
  onDone: () => void
}) {
  const t = useTranslations("extensions.U4")
  const inputId = useId()
  // The only copy of the typed secret in the UI. This component unmounts
  // when the dialog closes, so the text goes with it.
  const [value, setValue] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (busy || value === "") return
    setBusy(true)
    setError(null)
    const failure = await onSet(value)
    if (failure === null) {
      setValue("")
      onDone()
      return
    }
    setBusy(false)
    setError(failure)
  }

  return (
    <DialogContent className="sm:max-w-md">
      <form className="grid gap-4" onSubmit={(event) => void submit(event)}>
        <DialogHeader>
          <DialogTitle>{t("secret.dialogTitle", { title })}</DialogTitle>
          <DialogDescription>{t("secret.dialogHint")}</DialogDescription>
        </DialogHeader>
        <div className="grid gap-2">
          <Label htmlFor={inputId}>{t("secret.inputLabel")}</Label>
          {multiline ? (
            // Masked like a password box where the engine supports it
            // (`-webkit-text-security`: WebKit and Chromium).
            <Textarea
              id={inputId}
              rows={5}
              autoComplete="off"
              autoCorrect="off"
              autoCapitalize="off"
              spellCheck={false}
              placeholder={placeholder}
              value={value}
              disabled={busy}
              className="min-h-24 font-mono text-xs [-webkit-text-security:disc] md:text-xs"
              onChange={(event) => setValue(event.target.value)}
            />
          ) : (
            <Input
              id={inputId}
              type="password"
              autoComplete="off"
              autoCorrect="off"
              autoCapitalize="off"
              spellCheck={false}
              placeholder={placeholder}
              value={value}
              disabled={busy}
              onChange={(event) => setValue(event.target.value)}
            />
          )}
          {error && <p className="text-xs text-destructive">{error}</p>}
        </div>
        <DialogFooter>
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={() => {
              setValue("")
              onDone()
            }}
          >
            {t("secret.cancel")}
          </Button>
          <Button type="submit" disabled={busy || value === ""}>
            {t("secret.confirm")}
          </Button>
        </DialogFooter>
      </form>
    </DialogContent>
  )
}
