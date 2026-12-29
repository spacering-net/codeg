"use client"

/**
 * json-render's shadcn catalog drawn with Codeg's own components: every
 * catalog component with a counterpart in `components/ui` renders that
 * counterpart, so a card in a reply and an extension's declarative panel
 * look like the rest of Codeg (pill buttons and fields, Codeg's tabs,
 * menus, dialogs, drawers, spinner).
 *
 * Each one keeps json-render's contract as its own shadcn component has it
 * (`@json-render/shadcn` 0.21, `components.tsx`): the same props and
 * defaults, the same `$bindState` two-way bindings (a component without one
 * keeps its value to itself), the same events at the same moments, the same
 * validation (`checks`, `validateOn`) and its first error under the field.
 * Only the parts are Codeg's. What has no counterpart (Stack, Grid, Heading,
 * Text, Image, Alert, Accordion, Carousel) stays json-render's own, and
 * `./json-render-block.tsx` adds Card, Link, Table and the charts.
 */

import { useState } from "react"
import {
  useBoundProp,
  useFieldValidation,
  useStateBinding,
  type BaseComponentProps,
} from "@json-render/react"
import type { ShadcnProps } from "@json-render/shadcn"
import type { ValidationCheck } from "@json-render/core"
import { ChevronDown } from "lucide-react"

import {
  Avatar as UiAvatar,
  AvatarFallback,
  AvatarImage,
} from "@/components/ui/avatar"
import { Badge as UiBadge } from "@/components/ui/badge"
import { Button as UiButton } from "@/components/ui/button"
import { ButtonGroup as UiButtonGroup } from "@/components/ui/button-group"
import { Checkbox as UiCheckbox } from "@/components/ui/checkbox"
import {
  Collapsible as UiCollapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import {
  Dialog as UiDialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  Drawer as UiDrawer,
  DrawerContent,
  DrawerDescription,
  DrawerHeader,
  DrawerTitle,
} from "@/components/ui/drawer"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import {
  DropdownMenu as UiDropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Input as UiInput } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  Pagination as UiPagination,
  PaginationContent,
  PaginationEllipsis,
  PaginationItem,
  PaginationLink,
  PaginationNext,
  PaginationPrevious,
} from "@/components/ui/pagination"
import {
  Popover as UiPopover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { Progress as UiProgress } from "@/components/ui/progress"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import {
  Select as UiSelect,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Separator as UiSeparator } from "@/components/ui/separator"
import { Skeleton as UiSkeleton } from "@/components/ui/skeleton"
import { Slider as UiSlider } from "@/components/ui/slider"
import { Switch as UiSwitch } from "@/components/ui/switch"
import { SyncedSpinner } from "@/components/ui/synced-spinner"
import { Tabs as UiTabs, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { Textarea as UiTextarea } from "@/components/ui/textarea"
import { Toggle as UiToggle } from "@/components/ui/toggle"
import {
  ToggleGroup as UiToggleGroup,
  ToggleGroupItem,
} from "@/components/ui/toggle-group"
import {
  Tooltip as UiTooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"

// =============================================================================
// json-render's state and validation, as its components use them
// =============================================================================

/** A field's value: the state it is bound to (`$bindState`), `unset` while
 *  that holds nothing; without a binding its own, starting at `initial`. */
function useFieldValue<T>(
  propValue: T | undefined,
  bindingPath: string | undefined,
  initial: T,
  unset: T
): [T, (value: T) => void] {
  const [bound, setBound] = useBoundProp<T>(propValue, bindingPath)
  const [local, setLocal] = useState<T>(initial)
  return bindingPath ? [bound ?? unset, setBound] : [local, setLocal]
}

type ValidateOn = "change" | "blur" | "submit"

/** A bound field's `checks`, run when `validateOn` says (`run("blur")` on
 *  blur, `run("change")` on a change); a field without a binding or checks
 *  never validates. */
function useChecks(
  bindingPath: string | undefined,
  checks: ValidationCheck[] | null | undefined,
  validateOn: ValidateOn
): { errors: string[]; run: (moment: ValidateOn) => void } {
  const active = !!(bindingPath && checks?.length)
  const { errors, validate } = useFieldValidation(
    bindingPath ?? "",
    active ? { checks: checks ?? [], validateOn } : undefined
  )
  return {
    errors,
    run: (moment) => {
      if (active && validateOn === moment) validate()
    },
  }
}

function FieldError({ errors }: { errors: string[] }) {
  return errors.length > 0 ? (
    <p className="text-sm text-destructive">{errors[0]}</p>
  ) : null
}

/** json-render's page list: the first and last page, the current one and
 *  its neighbours, gaps as ellipses. */
function paginationRange(
  current: number,
  total: number
): Array<number | "ellipsis"> {
  if (total <= 7) return Array.from({ length: total }, (_, i) => i + 1)
  const pages: Array<number | "ellipsis"> = [1]
  if (current > 3) pages.push("ellipsis")
  const start = Math.max(2, current - 1)
  const end = Math.min(total - 1, current + 1)
  for (let i = start; i <= end; i++) pages.push(i)
  if (current < total - 2) pages.push("ellipsis")
  pages.push(total)
  return pages
}

function buttonVariant(variant: ShadcnProps<"Button">["variant"]) {
  return variant === "danger"
    ? "destructive"
    : variant === "secondary"
      ? "secondary"
      : "default"
}

/** A card's button, as wide as its words and never wider than what holds
 *  it: a label too long for the card (a phone's, often) wraps in it rather
 *  than run past its edge. */
export const CARD_BUTTON =
  "h-auto min-h-9 max-w-full py-1 text-start whitespace-normal wrap-anywhere"

// =============================================================================
// Layout
// =============================================================================

function Separator({ props }: BaseComponentProps<ShadcnProps<"Separator">>) {
  return (
    <UiSeparator
      orientation={props.orientation ?? "horizontal"}
      className={props.orientation === "vertical" ? "mx-2 h-full" : "my-3"}
    />
  )
}

function Tabs({
  props,
  children,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Tabs">>) {
  const tabs = props.tabs ?? []
  const [value, setValue] = useFieldValue<string>(
    props.value as string | undefined,
    bindings?.value,
    props.defaultValue ?? tabs[0]?.value ?? "",
    tabs[0]?.value ?? ""
  )
  return (
    <UiTabs
      // Never wider than what holds it (`Stack` in `./json-render-block.tsx`).
      className="max-w-full"
      value={value}
      onValueChange={(v) => {
        setValue(v)
        emit("change")
      }}
    >
      <TabsList>
        {tabs.map((tab) => (
          <TabsTrigger key={tab.value} value={tab.value}>
            {tab.label}
          </TabsTrigger>
        ))}
      </TabsList>
      {children}
    </UiTabs>
  )
}

function Collapsible({
  props,
  children,
}: BaseComponentProps<ShadcnProps<"Collapsible">>) {
  const [open, setOpen] = useState(props.defaultOpen ?? false)
  return (
    <UiCollapsible open={open} onOpenChange={setOpen} className="w-full">
      <CollapsibleTrigger asChild>
        <button
          type="button"
          className="flex w-full items-center justify-between gap-2 rounded-xl border border-border px-3 py-2 text-left text-sm font-medium transition-colors outline-none hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/50"
        >
          {props.title}
          <ChevronDown
            aria-hidden
            className={cn(
              "size-4 shrink-0 text-muted-foreground transition-transform",
              open && "rotate-180"
            )}
          />
        </button>
      </CollapsibleTrigger>
      <CollapsibleContent className="pt-2">{children}</CollapsibleContent>
    </UiCollapsible>
  )
}

function Dialog({
  props,
  children,
}: BaseComponentProps<ShadcnProps<"Dialog">>) {
  const [open, setOpen] = useStateBinding<boolean>(props.openPath ?? "")
  // Its host kept mounted but hidden (`overlay-host-hidden`, such as an
  // extension page behind another): drawn closed, its state left open, so
  // it is back when the host is. A dialog has no hidden mode of its own.
  const hostHidden = useOverlayHostHidden()
  return (
    <UiDialog
      open={(open ?? false) && !hostHidden}
      onOpenChange={(v) => setOpen(v)}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{props.title}</DialogTitle>
          {props.description ? (
            <DialogDescription>{props.description}</DialogDescription>
          ) : null}
        </DialogHeader>
        {children}
      </DialogContent>
    </UiDialog>
  )
}

function Drawer({
  props,
  children,
}: BaseComponentProps<ShadcnProps<"Drawer">>) {
  const [open, setOpen] = useStateBinding<boolean>(props.openPath ?? "")
  // A hidden host hides it itself (`overlay-host-hidden`), left open.
  return (
    <UiDrawer open={open ?? false} onOpenChange={(v) => setOpen(v)}>
      <DrawerContent>
        <DrawerHeader>
          <DrawerTitle>{props.title}</DrawerTitle>
          {props.description ? (
            <DrawerDescription>{props.description}</DrawerDescription>
          ) : null}
        </DrawerHeader>
        <div className="p-4">{children}</div>
      </DrawerContent>
    </UiDrawer>
  )
}

// =============================================================================
// Data display
// =============================================================================

function Avatar({ props }: BaseComponentProps<ShadcnProps<"Avatar">>) {
  const name = props.name || "?"
  const initials = name
    .split(" ")
    .map((part) => part[0])
    .join("")
    .slice(0, 2)
    .toUpperCase()
  return (
    <UiAvatar
      size={props.size === "lg" ? "lg" : props.size === "sm" ? "sm" : "default"}
    >
      {props.src ? <AvatarImage src={props.src} alt={name} /> : null}
      <AvatarFallback>{initials}</AvatarFallback>
    </UiAvatar>
  )
}

function Badge({ props }: BaseComponentProps<ShadcnProps<"Badge">>) {
  return <UiBadge variant={props.variant ?? "default"}>{props.text}</UiBadge>
}

function Progress({ props }: BaseComponentProps<ShadcnProps<"Progress">>) {
  const value = Math.min(100, Math.max(0, props.value || 0))
  return (
    <div className="space-y-2">
      {props.label ? (
        <Label className="text-sm text-muted-foreground">{props.label}</Label>
      ) : null}
      <UiProgress value={value} />
    </div>
  )
}

function Skeleton({ props }: BaseComponentProps<ShadcnProps<"Skeleton">>) {
  return (
    <UiSkeleton
      className={props.rounded ? "rounded-4xl" : undefined}
      style={{
        width: props.width ?? "100%",
        height: props.height ?? "1.25rem",
      }}
    />
  )
}

function Spinner({ props }: BaseComponentProps<ShadcnProps<"Spinner">>) {
  return (
    <div className="flex items-center gap-2">
      <SyncedSpinner
        className={cn(
          "text-muted-foreground",
          props.size === "lg"
            ? "size-8"
            : props.size === "sm"
              ? "size-4"
              : "size-6"
        )}
      />
      {props.label ? (
        <span className="text-sm text-muted-foreground">{props.label}</span>
      ) : null}
    </div>
  )
}

function Tooltip({ props }: BaseComponentProps<ShadcnProps<"Tooltip">>) {
  return (
    <TooltipProvider>
      <UiTooltip>
        <TooltipTrigger asChild>
          <span className="cursor-help text-sm underline decoration-dotted">
            {props.text}
          </span>
        </TooltipTrigger>
        <TooltipContent>
          <p>{props.content}</p>
        </TooltipContent>
      </UiTooltip>
    </TooltipProvider>
  )
}

function Popover({ props }: BaseComponentProps<ShadcnProps<"Popover">>) {
  return (
    <UiPopover>
      <PopoverTrigger asChild>
        <UiButton variant="outline" className={CARD_BUTTON}>
          {props.trigger}
        </UiButton>
      </PopoverTrigger>
      <PopoverContent className="w-64">
        <p className="text-sm">{props.content}</p>
      </PopoverContent>
    </UiPopover>
  )
}

// =============================================================================
// Form inputs
// =============================================================================

function Input({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Input">>) {
  const [value, setValue] = useFieldValue<string>(
    props.value as string | undefined,
    bindings?.value,
    "",
    ""
  )
  const { errors, run } = useChecks(
    bindings?.value,
    props.checks,
    props.validateOn ?? "blur"
  )
  return (
    <div className="space-y-2">
      {props.label ? (
        <Label htmlFor={props.name ?? undefined}>{props.label}</Label>
      ) : null}
      <UiInput
        id={props.name ?? undefined}
        name={props.name ?? undefined}
        type={props.type ?? "text"}
        placeholder={props.placeholder ?? ""}
        value={value}
        aria-invalid={errors.length > 0 || undefined}
        onChange={(e) => {
          setValue(e.target.value)
          run("change")
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") emit("submit")
        }}
        onFocus={() => emit("focus")}
        onBlur={() => {
          run("blur")
          emit("blur")
        }}
      />
      <FieldError errors={errors} />
    </div>
  )
}

function Textarea({
  props,
  bindings,
}: BaseComponentProps<ShadcnProps<"Textarea">>) {
  const [value, setValue] = useFieldValue<string>(
    props.value as string | undefined,
    bindings?.value,
    "",
    ""
  )
  const { errors, run } = useChecks(
    bindings?.value,
    props.checks,
    props.validateOn ?? "blur"
  )
  return (
    <div className="space-y-2">
      {props.label ? (
        <Label htmlFor={props.name ?? undefined}>{props.label}</Label>
      ) : null}
      <UiTextarea
        id={props.name ?? undefined}
        name={props.name ?? undefined}
        placeholder={props.placeholder ?? ""}
        rows={props.rows ?? 3}
        value={value}
        aria-invalid={errors.length > 0 || undefined}
        onChange={(e) => {
          setValue(e.target.value)
          run("change")
        }}
        onBlur={() => run("blur")}
      />
      <FieldError errors={errors} />
    </div>
  )
}

function Select({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Select">>) {
  const [value, setValue] = useFieldValue<string>(
    props.value as string | undefined,
    bindings?.value,
    "",
    ""
  )
  const options = (props.options ?? []).map((opt) =>
    typeof opt === "string" ? opt : String(opt ?? "")
  )
  // A select has no blur of its own: it validates on a change only.
  const { errors, run } = useChecks(
    bindings?.value,
    props.checks,
    props.validateOn ?? "change"
  )
  return (
    <div className="space-y-2">
      <Label>{props.label}</Label>
      <UiSelect
        value={value}
        onValueChange={(v) => {
          setValue(v)
          run("change")
          emit("change")
        }}
      >
        <SelectTrigger
          className="w-full"
          aria-invalid={errors.length > 0 || undefined}
        >
          <SelectValue placeholder={props.placeholder ?? "Select..."} />
        </SelectTrigger>
        <SelectContent>
          {options.map((opt, idx) => (
            <SelectItem key={`${idx}-${opt}`} value={opt || `option-${idx}`}>
              {opt}
            </SelectItem>
          ))}
        </SelectContent>
      </UiSelect>
      <FieldError errors={errors} />
    </div>
  )
}

function Checkbox({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Checkbox">>) {
  const [checked, setChecked] = useFieldValue<boolean>(
    props.checked as boolean | undefined,
    bindings?.checked,
    !!props.checked,
    false
  )
  const { errors, run } = useChecks(
    bindings?.checked,
    props.checks,
    props.validateOn ?? "change"
  )
  return (
    <div className="space-y-1">
      <div className="flex items-center gap-2">
        <UiCheckbox
          id={props.name ?? undefined}
          checked={checked}
          onCheckedChange={(c) => {
            setChecked(c === true)
            run("change")
            emit("change")
          }}
        />
        <Label htmlFor={props.name ?? undefined} className="cursor-pointer">
          {props.label}
        </Label>
      </div>
      <FieldError errors={errors} />
    </div>
  )
}

function Radio({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Radio">>) {
  const options = (props.options ?? []).map((opt) =>
    typeof opt === "string" ? opt : String(opt ?? "")
  )
  const [value, setValue] = useFieldValue<string>(
    props.value as string | undefined,
    bindings?.value,
    options[0] ?? "",
    ""
  )
  const { errors, run } = useChecks(
    bindings?.value,
    props.checks,
    props.validateOn ?? "change"
  )
  return (
    <div className="space-y-2">
      {props.label ? <Label>{props.label}</Label> : null}
      <RadioGroup
        value={value}
        onValueChange={(v) => {
          setValue(v)
          run("change")
          emit("change")
        }}
      >
        {options.map((opt, idx) => (
          <div key={`${idx}-${opt}`} className="flex items-center gap-2">
            <RadioGroupItem
              value={opt || `option-${idx}`}
              id={`${props.name}-${idx}-${opt}`}
            />
            <Label
              htmlFor={`${props.name}-${idx}-${opt}`}
              className="cursor-pointer"
            >
              {opt}
            </Label>
          </div>
        ))}
      </RadioGroup>
      <FieldError errors={errors} />
    </div>
  )
}

function Switch({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Switch">>) {
  const [checked, setChecked] = useFieldValue<boolean>(
    props.checked as boolean | undefined,
    bindings?.checked,
    !!props.checked,
    false
  )
  const { errors, run } = useChecks(
    bindings?.checked,
    props.checks,
    props.validateOn ?? "change"
  )
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between gap-2">
        <Label htmlFor={props.name ?? undefined} className="cursor-pointer">
          {props.label}
        </Label>
        <UiSwitch
          id={props.name ?? undefined}
          checked={checked}
          onCheckedChange={(c) => {
            setChecked(c)
            run("change")
            emit("change")
          }}
        />
      </div>
      <FieldError errors={errors} />
    </div>
  )
}

function Slider({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Slider">>) {
  const [value, setValue] = useFieldValue<number>(
    props.value as number | undefined,
    bindings?.value,
    props.min ?? 0,
    props.min ?? 0
  )
  return (
    <div className="space-y-2">
      {props.label ? (
        <div className="flex justify-between">
          <Label className="text-sm">{props.label}</Label>
          <span className="text-sm text-muted-foreground">{value}</span>
        </div>
      ) : null}
      <UiSlider
        value={[value]}
        min={props.min ?? 0}
        max={props.max ?? 100}
        step={props.step ?? 1}
        onValueChange={(v) => {
          setValue(v[0] ?? 0)
          emit("change")
        }}
      />
    </div>
  )
}

// =============================================================================
// Actions
// =============================================================================

function Button({ props, emit }: BaseComponentProps<ShadcnProps<"Button">>) {
  return (
    <UiButton
      variant={buttonVariant(props.variant)}
      className={CARD_BUTTON}
      disabled={props.disabled ?? false}
      onClick={() => emit("press")}
    >
      {props.label}
    </UiButton>
  )
}

function DropdownMenu({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"DropdownMenu">>) {
  const items = props.items ?? []
  const [, setBoundValue] = useBoundProp<string>(
    props.value as string | undefined,
    bindings?.value
  )
  return (
    <UiDropdownMenu>
      <DropdownMenuTrigger asChild>
        <UiButton variant="outline" className={CARD_BUTTON}>
          {props.label}
        </UiButton>
      </DropdownMenuTrigger>
      <DropdownMenuContent>
        {items.map((item) => (
          <DropdownMenuItem
            key={item.value}
            onClick={() => {
              setBoundValue(item.value)
              emit("select")
            }}
          >
            {item.label}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </UiDropdownMenu>
  )
}

function Toggle({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Toggle">>) {
  const [pressed, setPressed] = useFieldValue<boolean>(
    props.pressed as boolean | undefined,
    bindings?.pressed,
    props.pressed ?? false,
    false
  )
  return (
    <UiToggle
      variant={props.variant ?? "default"}
      pressed={pressed}
      onPressedChange={(v) => {
        setPressed(v)
        emit("change")
      }}
    >
      {props.label}
    </UiToggle>
  )
}

function ToggleGroup({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"ToggleGroup">>) {
  const items = props.items ?? []
  const [value, setValue] = useFieldValue<string>(
    props.value as string | undefined,
    bindings?.value,
    items[0]?.value ?? "",
    ""
  )
  const itemElements = items.map((item) => (
    <ToggleGroupItem key={item.value} value={item.value}>
      {item.label}
    </ToggleGroupItem>
  ))
  if (props.type === "multiple") {
    // Several picked: their values joined with commas, as json-render keeps
    // them.
    return (
      <UiToggleGroup
        type="multiple"
        value={value ? value.split(",").filter(Boolean) : []}
        onValueChange={(v) => {
          setValue(v.join(","))
          emit("change")
        }}
      >
        {itemElements}
      </UiToggleGroup>
    )
  }
  return (
    <UiToggleGroup
      type="single"
      value={value}
      onValueChange={(v) => {
        // One is always picked: pressing it again keeps it.
        if (v) {
          setValue(v)
          emit("change")
        }
      }}
    >
      {itemElements}
    </UiToggleGroup>
  )
}

function ButtonGroup({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"ButtonGroup">>) {
  const buttons = props.buttons ?? []
  const [value, setValue] = useFieldValue<string>(
    props.selected as string | undefined,
    bindings?.selected,
    buttons[0]?.value ?? "",
    ""
  )
  return (
    <UiButtonGroup>
      {buttons.map((btn) => (
        <UiButton
          key={btn.value}
          variant={value === btn.value ? "default" : "outline"}
          aria-pressed={value === btn.value}
          onClick={() => {
            setValue(btn.value)
            emit("change")
          }}
        >
          {btn.label}
        </UiButton>
      ))}
    </UiButtonGroup>
  )
}

function Pagination({
  props,
  bindings,
  emit,
}: BaseComponentProps<ShadcnProps<"Pagination">>) {
  const [boundPage, setBoundPage] = useBoundProp<number>(
    props.page as number | undefined,
    bindings?.page
  )
  const currentPage = boundPage ?? 1
  const totalPages = props.totalPages ?? 1
  const goTo = (page: number) => {
    setBoundPage(page)
    emit("change")
  }
  return (
    <UiPagination aria-label="pagination">
      <PaginationContent>
        <PaginationItem>
          <PaginationPrevious
            aria-label="Go to previous page"
            onClick={() => {
              if (currentPage > 1) goTo(currentPage - 1)
            }}
          />
        </PaginationItem>
        {paginationRange(currentPage, totalPages).map((page, idx) =>
          page === "ellipsis" ? (
            <PaginationItem key={`ellipsis-${idx}`}>
              <PaginationEllipsis />
            </PaginationItem>
          ) : (
            <PaginationItem key={page}>
              <PaginationLink
                isActive={page === currentPage}
                onClick={() => goTo(page)}
              >
                {page}
              </PaginationLink>
            </PaginationItem>
          )
        )}
        <PaginationItem>
          <PaginationNext
            aria-label="Go to next page"
            onClick={() => {
              if (currentPage < totalPages) goTo(currentPage + 1)
            }}
          />
        </PaginationItem>
      </PaginationContent>
    </UiPagination>
  )
}

/** The catalog components Codeg draws with its own parts. */
export const codegJsonRenderComponents = {
  Separator,
  Tabs,
  Collapsible,
  Dialog,
  Drawer,
  Avatar,
  Badge,
  Progress,
  Skeleton,
  Spinner,
  Tooltip,
  Popover,
  Input,
  Textarea,
  Select,
  Checkbox,
  Radio,
  Switch,
  Slider,
  Button,
  DropdownMenu,
  Toggle,
  ToggleGroup,
  ButtonGroup,
  Pagination,
}
