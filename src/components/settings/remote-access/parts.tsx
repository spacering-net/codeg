"use client"

// Building blocks shared by the Remote access page. Every list on the page
// is made of the same row — a 36px icon box, a title with one line under it,
// and the controls on the right — so text columns and switches line up from
// the status card at the top to the last row of the last section. The
// controls end in a fixed 28px slot (a ⋯ menu or an expand chevron, empty
// when the row has neither) before the switch or button, so every switch
// sits on one vertical line.

import {
  useCallback,
  useRef,
  useState,
  type MouseEvent,
  type ReactNode,
} from "react"
import { ChevronDown, MoreHorizontal } from "lucide-react"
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
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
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
  off: "bg-muted-foreground/45",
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
        "inline-block size-1.5 shrink-0 rounded-full",
        DOT_TONE[tone],
        className
      )}
    />
  )
}

/** Text in the warning colour (a problem said in a row's line). */
export const WARN_TEXT = "text-amber-700 dark:text-amber-400"
/** Text in the "all is well" colour. */
export const OK_TEXT = "text-emerald-700 dark:text-emerald-400"

/** A small rounded label after a title. */
export function Pill({
  variant = "muted",
  children,
}: {
  variant?: "muted" | "outline" | "warn"
  children: ReactNode
}) {
  return (
    <span
      className={cn(
        "inline-flex h-5 shrink-0 items-center rounded-4xl px-2 text-[11px] font-medium whitespace-nowrap",
        variant === "muted" && "bg-muted text-muted-foreground",
        variant === "outline" && "border text-muted-foreground",
        variant === "warn" && cn("bg-amber-500/15", WARN_TEXT)
      )}
    >
      {children}
    </span>
  )
}

/** The 36px rounded square a row's glyph sits in. */
export function IconBox({
  children,
  className,
}: {
  children: ReactNode
  className?: string
}) {
  return (
    <span
      className={cn(
        "relative grid size-9 shrink-0 place-items-center rounded-lg bg-muted text-muted-foreground",
        className
      )}
    >
      {children}
    </span>
  )
}

const ROW_COLUMNS =
  "grid grid-cols-[2.25rem_minmax(0,1fr)_auto] items-center gap-x-3"

/** The grid every row and the status card share. */
export const ROW_GRID = `${ROW_COLUMNS} px-4 py-3 min-h-16`

/** What a click on a row's own controls lands in; it never toggles the row. */
const ROW_CONTROL_SELECTOR =
  "button, a, input, select, textarea, label, [role=switch], [role=combobox], [role=menuitem], [role=option], [role=checkbox]"

/**
 * One row: icon, title (with its pills) over one line of state, controls on
 * the right, and — when expanded — settings under it from the text column.
 *
 * The header is a grid of its own with a fixed minimum height, so opening
 * the settings under it never moves the icon, the text or the switch. With
 * `onToggle`, a click anywhere on the row outside its controls and its
 * settings expands or collapses it (the chevron stays the keyboard way).
 */
export function ItemRow({
  icon,
  title,
  line,
  controls,
  detail,
  onToggle,
  className,
}: {
  icon: ReactNode
  title: ReactNode
  line?: ReactNode
  controls?: ReactNode
  detail?: ReactNode
  onToggle?: () => void
  className?: string
}) {
  const detailRef = useRef<HTMLDivElement>(null)

  const onClick = onToggle
    ? (e: MouseEvent<HTMLDivElement>) => {
        const target = e.target as Element
        // React bubbles clicks out of portals (menus, selects) too.
        if (!e.currentTarget.contains(target)) return
        if (detailRef.current?.contains(target)) return
        if (target.closest(ROW_CONTROL_SELECTOR)) return
        // Letting go after selecting text in the row is not a click on it.
        const selection = window.getSelection()
        if (
          selection &&
          !selection.isCollapsed &&
          e.currentTarget.contains(selection.anchorNode)
        ) {
          return
        }
        onToggle()
      }
    : undefined

  return (
    <div
      className={cn("px-4 py-3", onToggle && "cursor-pointer", className)}
      onClick={onClick}
    >
      <div className={cn(ROW_COLUMNS, "min-h-10")}>
        {icon}
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-1.5 text-[13px] leading-5 font-medium">
            {title}
          </div>
          {line ? (
            <div className="mt-px flex min-w-0 flex-wrap items-center gap-x-1.5 text-xs leading-[18px] text-muted-foreground">
              {line}
            </div>
          ) : null}
        </div>
        <div className="flex items-center gap-2 justify-self-end">
          {controls}
        </div>
      </div>
      {detail ? (
        <div ref={detailRef} className="cursor-auto ps-12">
          {detail}
        </div>
      ) : null}
    </div>
  )
}

/** The fixed secondary place left of a row's switch; empty keeps the
 *  switches aligned. */
export function Slot({ children }: { children?: ReactNode }) {
  return (
    <span className="inline-flex w-7 shrink-0 justify-center">{children}</span>
  )
}

/** The expand/collapse chevron of a row's slot. */
export function ExpandButton({
  open,
  onOpenChange,
  label,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** What is expanded, for screen readers. */
  label: string
}) {
  const t = useTranslations("RemoteAccessSettings")
  return (
    <Button
      size="icon-sm"
      variant="ghost"
      className="size-7"
      aria-expanded={open}
      aria-label={label}
      title={open ? t("collapse") : t("expand")}
      onClick={() => onOpenChange(!open)}
    >
      <ChevronDown
        className={cn("size-3.5 transition-transform", open && "rotate-180")}
      />
    </Button>
  )
}

export interface RowMenuItem {
  key: string
  label: string
  icon: ReactNode
  destructive?: boolean
  onSelect: () => void
}

/** The ⋯ menu of a row's slot. */
export function RowMenu({
  label,
  items,
  disabled,
}: {
  label: string
  items: RowMenuItem[]
  disabled?: boolean
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          size="icon-sm"
          variant="ghost"
          className="size-7"
          aria-label={label}
          title={label}
          disabled={disabled}
        >
          <MoreHorizontal className="size-4" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-36">
        {items.map((item) => (
          <DropdownMenuItem
            key={item.key}
            variant={item.destructive ? "destructive" : "default"}
            onSelect={item.onSelect}
          >
            {item.icon}
            {item.label}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The settings an expanded row holds, from its text column down. */
export function SubRows({ children }: { children: ReactNode }) {
  return <div className="mt-2.5">{children}</div>
}

/** One setting of an expanded row: its name and a line on the left, its
 *  control (240px) on the right, flush with the switch above.
 *
 *  Narrower than `sm` (a phone) a 240px control would leave the name a few
 *  words a line, so the control goes under it, across the row — a field in
 *  it marks itself `max-sm:flex-1` to fill that line. `inline` keeps a
 *  control small enough for the name's line (a switch, one button) there. */
export function SubRow({
  label,
  hint,
  inline,
  children,
}: {
  label: ReactNode
  hint?: ReactNode
  inline?: boolean
  children: ReactNode
}) {
  return (
    <div
      className={cn(
        "flex min-h-[52px] items-center gap-4 border-t py-2 last:pb-0",
        !inline && "max-sm:flex-col max-sm:items-stretch max-sm:gap-2"
      )}
    >
      <div className={cn("min-w-0 flex-1", !inline && "max-sm:flex-none")}>
        <div className="text-[13px] font-medium">{label}</div>
        {hint ? (
          <div className="mt-px text-xs text-muted-foreground">{hint}</div>
        ) : null}
      </div>
      <div
        className={cn(
          "flex shrink-0 items-center gap-1.5",
          !inline && "max-sm:empty:hidden"
        )}
      >
        {children}
      </div>
    </div>
  )
}

/** A section: a heading (title, one line, something on the right) over its
 *  card of rows. */
export function Section({
  title,
  description,
  aside,
  children,
  label,
}: {
  title: ReactNode
  description?: ReactNode
  aside?: ReactNode
  children: ReactNode
  /** The section's accessible name, when the title is not plain text. */
  label?: string
}) {
  return (
    <section className="flex flex-col gap-2" aria-label={label}>
      <div className="flex items-end justify-between gap-3 px-0.5">
        <div className="min-w-0">
          <h2 className="text-[13px] font-semibold">{title}</h2>
          {description ? (
            <p className="mt-0.5 text-xs text-muted-foreground">
              {description}
            </p>
          ) : null}
        </div>
        {aside}
      </div>
      <div className="divide-y divide-border rounded-xl border bg-card">
        {children}
      </div>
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
          <DialogDescription>
            {t("dialogs.rename.description")}
          </DialogDescription>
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
