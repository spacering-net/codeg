"use client"

import {
  useCallback,
  useLayoutEffect,
  useRef,
  useState,
  type ComponentProps,
  type CSSProperties,
  type ReactElement,
  type ReactNode,
  type SyntheticEvent,
} from "react"
import { ArrowLeft, Search } from "lucide-react"
import { useTranslations } from "next-intl"
import { Slot } from "radix-ui"

import {
  MOBILE_BACK_ICON,
  MOBILE_ICON_BUTTON,
} from "@/components/mobile/mobile-metrics"
import { Drawer, DrawerContent, DrawerTitle } from "@/components/ui/drawer"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { cn } from "@/lib/utils"

/** What a sheet's second level shows, over its first. */
export interface PhoneSheetPage {
  title: string
  hint?: ReactNode
  /** Back to the first level: its arrow, Escape, a system back. */
  onBack: () => void
  /** As `PhoneSheet`'s. */
  tall?: boolean
  children: ReactNode
}

interface PhoneSheetProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  /** The title is only read out: what is in the sheet shows what it is. */
  titleHidden?: boolean
  hint?: ReactNode
  /** The button it opens from. */
  trigger: ReactElement
  /** What is in it is a column that scrolls a part of itself
   *  (`PhoneSheetScroll`). Otherwise the sheet scrolls all of it. */
  column?: boolean
  /** A `column` for a long list, or one that loads late: the sheet stands at
   *  its full height whatever is in it, rather than as tall as that is. */
  tall?: boolean
  /** The second level, while there is one. The first stays as it was under
   *  it: its search, its place in the list. */
  page?: PhoneSheetPage | null
  /** Mounted only while it is open. */
  children: ReactNode
}

/** The height of the on-screen keyboard counts as room below, not as the
 *  sheet's (`--kb-inset`, see `useKeyboardInset`). */
const MAX_HEIGHT =
  "min(80dvh + var(--kb-inset, 0px), 100dvh - var(--safe-top, 0px) - 0.5rem)"
const PADDING_BOTTOM = "max(var(--safe-bottom, 0px), var(--kb-inset, 0px))"

/** React passes what happens in a portal on to what the sheet is rendered in:
 *  a tap on it would focus the composer behind it, a long press open the
 *  composer's menu. */
const stop = (event: SyntheticEvent) => event.stopPropagation()

/**
 * Where a control of the phone UI opens what it has to pick from: a sheet from
 * the bottom of the screen, under a dimmed page, dragged or tapped away. What
 * a menu would open beside itself is the sheet's second level (`page`), as a
 * phone has no room beside anything. It holds a history entry for each level,
 * so a system back goes up one.
 */
export function PhoneSheet({
  open,
  onOpenChange,
  title,
  titleHidden = false,
  hint,
  trigger,
  tall = false,
  column = tall,
  page = null,
  children,
}: PhoneSheetProps) {
  useHistoryBackDismiss(open, () => onOpenChange(false))
  useHistoryBackDismiss(open && page !== null, () => page?.onBack())
  // A tall first level keeps its height under the second.
  const isTall = tall || page?.tall
  const style: CSSProperties = {
    maxHeight: MAX_HEIGHT,
    paddingBottom: PADDING_BOTTOM,
    ...(isTall ? { height: MAX_HEIGHT } : {}),
  }
  return (
    <>
      <Slot.Root
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => onOpenChange(true)}
      >
        {trigger}
      </Slot.Root>
      <div
        className="contents"
        onClick={stop}
        onPointerDown={stop}
        onMouseDown={stop}
        onContextMenu={stop}
      >
        <Drawer
          open={open}
          onOpenChange={(next, details) => {
            if (!next && page && details.reason === "escape-key") {
              details.cancel()
              page.onBack()
              return
            }
            onOpenChange(next)
          }}
          swipeDirection="down"
          modal
          disablePointerDismissal={false}
        >
          <DrawerContent
            showCloseButton={false}
            className="p-0 md:mx-auto md:max-w-lg"
            style={style}
          >
            <Levels
              title={title}
              titleHidden={titleHidden}
              hint={hint}
              column={column}
              page={page}
            >
              {children}
            </Levels>
          </DrawerContent>
        </Drawer>
      </div>
    </>
  )
}

/** Both levels in one cell, so the sheet is as tall as the taller. */
function Levels({
  title,
  titleHidden,
  hint,
  column,
  page,
  children,
}: Pick<
  PhoneSheetProps,
  "title" | "titleHidden" | "hint" | "column" | "children"
> & {
  page: PhoneSheetPage | null
}) {
  const t = useTranslations("Mobile")
  const firstRef = useRef<HTMLDivElement | null>(null)
  const pageRef = useRef<HTMLDivElement | null>(null)
  const cameFrom = useRef<HTMLElement | null>(null)
  const hasPage = page !== null
  // Focus goes with the levels, and back to the row the second was opened
  // from — not to a search box, which would bring the keyboard up again.
  useLayoutEffect(() => {
    if (hasPage) {
      const active = document.activeElement
      cameFrom.current =
        active instanceof HTMLElement &&
        !(active instanceof HTMLInputElement) &&
        firstRef.current?.contains(active)
          ? active
          : null
      pageRef.current?.focus({ preventScroll: true })
      return
    }
    cameFrom.current?.focus({ preventScroll: true })
    cameFrom.current = null
  }, [hasPage])

  return (
    <div className="grid min-h-0 flex-1 grid-cols-[minmax(0,1fr)] grid-rows-[minmax(0,1fr)] *:col-start-1 *:row-start-1">
      <div
        ref={firstRef}
        inert={hasPage}
        className={cn("flex min-h-0 flex-col", hasPage && "invisible")}
      >
        <header
          className={cn(
            "shrink-0 px-4.5",
            titleHidden && !hint ? "pt-2" : "pt-4 pb-1.5"
          )}
        >
          <DrawerTitle
            className={cn(
              "truncate text-base font-semibold",
              titleHidden && "sr-only"
            )}
          >
            {title}
          </DrawerTitle>
          <Hint>{hint}</Hint>
        </header>
        <Body column={column}>{children}</Body>
      </div>
      {page ? (
        <div
          ref={pageRef}
          role="group"
          aria-label={page.title}
          tabIndex={-1}
          data-slot="phone-sheet-page"
          className="flex min-h-0 animate-in flex-col duration-200 outline-none fade-in-0 slide-in-from-right-6 motion-reduce:animate-none rtl:slide-in-from-left-6"
        >
          <header className="flex shrink-0 items-start gap-1 ps-2 pe-4.5 pt-2 pb-1.5">
            <button
              type="button"
              aria-label={t("back")}
              className={MOBILE_ICON_BUTTON}
              onClick={page.onBack}
            >
              <ArrowLeft className={MOBILE_BACK_ICON} aria-hidden />
            </button>
            <div className="min-w-0 flex-1 pt-2">
              {/* Whole, on as many lines as it takes: what it names (a
                  branch) may be told apart only at its end. */}
              <p className="text-base font-semibold wrap-anywhere">
                {page.title}
              </p>
              <Hint>{page.hint}</Hint>
            </div>
          </header>
          <Body column={page.tall}>{page.children}</Body>
        </div>
      ) : null}
    </div>
  )
}

function Hint({ children }: { children: ReactNode }) {
  if (!children) return null
  return (
    <p className="text-xs leading-5 wrap-anywhere text-muted-foreground">
      {children}
    </p>
  )
}

function Body({
  column = false,
  children,
}: {
  column?: boolean
  children: ReactNode
}) {
  return column ? (
    <div className="flex min-h-0 flex-1 flex-col">{children}</div>
  ) : (
    <PhoneSheetScroll>{children}</PhoneSheetScroll>
  )
}

/**
 * What scrolls in a sheet. As tall as what is in it has been: standing on the
 * bottom of the screen, a sheet that shrank would take the controls at its top
 * from under the finger (the agents, while the picked one's settings load; a
 * search box, as its list gets shorter).
 */
export function PhoneSheetScroll({
  least = "auto",
  children,
}: {
  /** The least it is tall while the screen has the room, as a CSS length. */
  least?: string
  children: ReactNode
}) {
  const [tallest, setTallest] = useState(0)
  const contentRef = useCallback((content: HTMLDivElement | null) => {
    if (!content || typeof ResizeObserver === "undefined") return
    const observer = new ResizeObserver(() => {
      const height = content.offsetHeight
      setTallest((before) => Math.max(before, height))
    })
    observer.observe(content)
    return () => observer.disconnect()
  }, [])
  return (
    <div
      className="min-h-0 shrink grow overflow-y-auto overscroll-contain"
      style={{
        flexBasis:
          tallest === 0
            ? least
            : least === "auto"
              ? tallest
              : `max(${tallest}px, ${least})`,
      }}
    >
      <div ref={contentRef} className="p-1.5 pt-0">
        {children}
      </div>
    </div>
  )
}

/** One row of a sheet: a finger tall, its text where the sheet's title is. */
export const PHONE_SHEET_ROW =
  "flex min-h-12 w-full items-center gap-3 rounded-xl px-3 py-2.5 text-start text-sm leading-5 transition-colors outline-none active:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-50"

/** The search box over a sheet's list. It takes no focus on its own,
 *  which would bring the keyboard up over a list opened to tap in. */
export function PhoneSheetSearch({
  className,
  ...props
}: ComponentProps<"input">) {
  return (
    <div className="shrink-0 px-3 pt-1 pb-2">
      <div
        data-decor-part="field"
        className="flex h-10 items-center gap-2 rounded-xl bg-muted px-3"
      >
        <Search aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <input
          type="text"
          spellCheck={false}
          autoComplete="off"
          autoCapitalize="none"
          autoCorrect="off"
          enterKeyHint="search"
          className={cn(
            "h-full min-w-0 flex-1 bg-transparent text-sm outline-none placeholder:text-muted-foreground",
            className
          )}
          {...props}
        />
      </div>
    </div>
  )
}
