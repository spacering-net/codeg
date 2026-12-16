"use client"

// Small building blocks shared by the Remote access page's sections: the
// status dot, a method card's shell, and the two dialogs the page asks
// through (confirm a destructive action, rename something).

import { useCallback, useState, type ReactNode } from "react"
import type { LucideIcon } from "lucide-react"
import { useTranslations } from "next-intl"

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { cn } from "@/lib/utils"

import type { StatusTone, Translate } from "./relay-text"

/** The page's translator with plain string keys, for the helpers in
 *  `relay-text.ts` that build keys from backend codes. */
export function useLooseT(): Translate {
  const t = useTranslations("RemoteAccessSettings")
  return useCallback(
    (key: string, values?: Record<string, string | number>) =>
      t(key as Parameters<typeof t>[0], values),
    [t]
  )
}

const DOT_TONE: Record<StatusTone, string> = {
  ok: "bg-emerald-500",
  warn: "bg-amber-500",
  busy: "bg-sky-500 animate-pulse",
  error: "bg-destructive",
  off: "bg-muted-foreground/40",
}

export function StatusDot({
  tone,
  className,
}: {
  tone: StatusTone
  className?: string
}) {
  return (
    <span
      aria-hidden="true"
      data-tone={tone}
      className={cn(
        "inline-block size-2 shrink-0 rounded-full",
        DOT_TONE[tone],
        className
      )}
    />
  )
}

const PILL_TONE: Record<"ok" | "warn" | "muted", string> = {
  ok: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-400",
  warn: "bg-amber-500/10 text-amber-700 dark:text-amber-400",
  muted: "bg-muted text-muted-foreground",
}

/** A small rounded state label next to a title. */
export function StatePill({
  tone,
  children,
}: {
  tone: "ok" | "warn" | "muted"
  children: ReactNode
}) {
  return (
    <span
      className={cn(
        "inline-flex h-5 shrink-0 items-center rounded-full px-2 text-2xs font-medium",
        PILL_TONE[tone]
      )}
    >
      {children}
    </span>
  )
}

/**
 * One access method: glyph, title with its state, what it is for, three
 * short tags, and its switch (or a note in its place) on the right. The
 * settings it gates go in `children`, under a hairline.
 */
export function MethodCard({
  icon: Icon,
  title,
  state,
  description,
  tags,
  control,
  children,
}: {
  icon: LucideIcon
  title: ReactNode
  state?: ReactNode
  description: ReactNode
  tags: string[]
  control?: ReactNode
  children?: ReactNode
}) {
  return (
    <section className="overflow-hidden rounded-xl border bg-card">
      <div className="flex items-start gap-3 p-4">
        <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground">
          <Icon className="size-4" aria-hidden="true" />
        </span>
        <div className="min-w-0 flex-1 space-y-1">
          <h3 className="flex flex-wrap items-center gap-2 text-sm font-semibold">
            {title}
            {state}
          </h3>
          <p className="text-xs leading-5 text-muted-foreground">
            {description}
          </p>
          <div className="flex flex-wrap gap-1.5 pt-1">
            {tags.map((tag) => (
              <span
                key={tag}
                className="rounded-full border px-2 py-0.5 text-2xs text-muted-foreground"
              >
                {tag}
              </span>
            ))}
          </div>
        </div>
        {control ? <div className="shrink-0">{control}</div> : null}
      </div>
      {children ? (
        <div className="space-y-4 border-t p-4">{children}</div>
      ) : null}
    </section>
  )
}

/** Asks before something that cannot be undone. */
export function ConfirmDialog({
  open,
  onOpenChange,
  title,
  description,
  confirmLabel,
  onConfirm,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: ReactNode
  description: ReactNode
  confirmLabel: ReactNode
  onConfirm: () => void
}) {
  const t = useTranslations("RemoteAccessSettings")
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("dialogs.cancel")}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={onConfirm}>
            {confirmLabel}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

/**
 * Renames a device or a relay. Mounted only while open (the caller keys it
 * on what is being renamed), so the field starts from the current name.
 */
export function RenameDialog({
  title,
  initialName,
  onOpenChange,
  onSave,
}: {
  title: ReactNode
  initialName: string
  onOpenChange: (open: boolean) => void
  /** Answers whether it was saved; a failure is the caller's to say. */
  onSave: (name: string) => Promise<boolean>
}) {
  const t = useTranslations("RemoteAccessSettings")
  const [name, setName] = useState(initialName)
  const [saving, setSaving] = useState(false)
  const trimmed = name.trim()

  const save = async () => {
    if (!trimmed || saving) return
    setSaving(true)
    const saved = await onSave(trimmed)
    setSaving(false)
    if (saved) onOpenChange(false)
  }

  return (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-sm">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
        </DialogHeader>
        <form
          className="space-y-4"
          onSubmit={(e) => {
            e.preventDefault()
            void save()
          }}
        >
          <Input
            aria-label={t("dialogs.rename.label")}
            value={name}
            maxLength={64}
            autoFocus
            onChange={(e) => setName(e.target.value)}
          />
          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              onClick={() => onOpenChange(false)}
            >
              {t("dialogs.cancel")}
            </Button>
            <Button type="submit" disabled={!trimmed || saving}>
              {t("dialogs.rename.save")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
