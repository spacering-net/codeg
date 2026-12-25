"use client"

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ComponentProps,
  type KeyboardEvent,
  type ReactNode,
} from "react"
import { Reorder } from "motion/react"
import { Tabs as TabsPrimitive } from "radix-ui"
import { useTabReselect } from "@/hooks/use-tab-reselect"
import {
  acquireDragSelectionGuard,
  releaseDragSelectionGuard,
} from "@/lib/drag-selection-guard"
import {
  getAuxTabOrder,
  isExtensionAuxTab,
  mergeAuxTabOrder,
  moveAuxTab,
  sameAuxTabOrder,
  saveAuxTabOrder,
  visibleAuxTabOrder,
  type AuxTabKey,
  type AuxTabOrder,
} from "@/lib/aux-panel-tab-order"
import { cn } from "@/lib/utils"

// Built on the Radix primitives rather than the shared `ui/tabs` wrappers:
// those are a horizontal segmented control (rounded track, full-height
// equal-flex triggers, `dark:` colours that outrank a `data-[state]` override),
// and an icon rail would have to undo nearly every class. The primitives keep
// what matters — the Tabs context, roving focus, and the trigger ids each
// panel's `aria-labelledby` points at.
/** A tab of the rail: an icon button, tinted while selected. */
const AUX_RAIL_TRIGGER_CLASS = cn(
  "flex size-8 items-center justify-center rounded-lg text-muted-foreground outline-none transition-colors",
  "hover:bg-foreground/[0.06] hover:text-foreground",
  "focus-visible:ring-2 focus-visible:ring-ring/50",
  // `data-*` rules come after `hover:` in the generated CSS, so the selected
  // tab keeps its tint under the pointer.
  "data-[state=active]:bg-primary/10 data-[state=active]:text-primary",
  // A tab listed before it can be used (a chat's Files before its first
  // message): dimmed, and no hover tint. Pointer events stay on so its
  // title can say why.
  "disabled:cursor-not-allowed disabled:bg-transparent disabled:text-muted-foreground disabled:opacity-40",
  "[&_svg]:pointer-events-none [&_svg]:shrink-0"
)

export function AuxPanelTabButton({
  label,
  title = label,
  className,
  ...props
}: ComponentProps<"button"> & { label: string }) {
  return (
    <button
      {...props}
      type="button"
      title={title}
      aria-label={label}
      data-slot="aux-panel-tab-button"
      className={cn(AUX_RAIL_TRIGGER_CLASS, className)}
    />
  )
}

/** The rail itself, down the end edge of the panel's island — the two show
 *  and hide together, so they are one island, the start border dividing them.
 *  `py-1` centres the first icon on the island's h-10 header row. The island
 *  ends an `--island-gap` short of the window edge (the workspace's margin),
 *  so `3rem - gap` wide puts the icons half a gap in from 1.5rem off the
 *  window edge — about under the settings button of the corner overlay above
 *  (`pr-3` + half an `h-6 w-6` button) — while leaving the icons room either
 *  side; lining them up exactly would squeeze the rail to an icon's width. */
const AUX_RAIL_CLASS =
  "flex w-[calc(3rem_-_var(--island-gap))] shrink-0 flex-col items-center border-s border-border/50 py-1"

/** Alt+↑/↓ moves the focused tab — the keyboard way to do what a drag does.
 *  Radix's roving focus ignores modified arrows, so the two never collide. */
const MOVE_KEYS = "Alt+ArrowUp Alt+ArrowDown"

const WHILE_DRAG = { scale: 1.08 }

interface AuxPanelTabRailProps {
  /** The tabs to list, top to bottom. */
  tabs: AuxTabOrder
  /**
   * Off while only Session Details is shown (no folder open): the rail
   * is `hidden` then — display:none takes its lone trigger out of the tab
   * order, while the trigger stays in the DOM so the panel's
   * `aria-labelledby` still resolves to a name.
   */
  visible: boolean
  /** A tab's glyph, drawn at `className`'s size: a lucide icon, or an
   *  extension's packaged image. */
  iconOf: (tab: AuxTabKey, className: string) => ReactNode
  labelOf: (tab: AuxTabKey) => string
  /** The tab the panel shows: the one whose click closes it. */
  activeTab: AuxTabKey
  /** Tabs listed but not usable yet, each with the reason its hover shows. */
  disabledTabs?: ReadonlyMap<AuxTabKey, string>
  /** A click on the tab that was already selected. */
  onReselect: () => void
}

/**
 * The stored order as this rail shows it right now: only the tabs in `tabs`,
 * so an absent extension tab (kept in the stored order), or a built-in tab a
 * chat conversation doesn't offer, is left out of what a drag or a nudge
 * moves around.
 */
function currentShownOrder(tabs: AuxTabOrder): AuxTabOrder {
  const order = visibleAuxTabOrder(
    getAuxTabOrder(),
    tabs.filter(isExtensionAuxTab)
  )
  const shown = new Set<AuxTabKey>(tabs)
  return order.filter((tab) => shown.has(tab))
}

/** Store a reordered view, keeping the absent extension tabs' slots. */
function saveShownOrder(shown: AuxTabOrder): void {
  saveAuxTabOrder(mergeAuxTabOrder(getAuxTabOrder(), shown))
}

/**
 * The aux panel's tab switcher: a vertical icon rail down the panel's right
 * edge, under the window-chrome strip. Drag a tab (or Alt+↑/↓ on a focused one)
 * to reorder; the order is stored per device and followed live by every other
 * window (see `aux-panel-tab-order.ts`).
 *
 * While a drag is in flight the rail shows a local draft of the order, so the
 * tabs move freely under the pointer and the preference — which other windows
 * are listening to — is written once, on release.
 *
 * Clicking the tab that is already selected hides the panel (see
 * `useTabReselect`); a drag that starts on it does not.
 *
 * Extension tabs move like the built-in ones. The stored order also holds
 * extension tabs that are away right now; a reorder here moves only what is
 * shown and writes the result back around them.
 */
export function AuxPanelTabRail({
  tabs,
  visible,
  iconOf,
  labelOf,
  activeTab,
  disabledTabs,
  onReselect,
}: AuxPanelTabRailProps) {
  const [dragOrder, setDragOrder] = useState<AuxTabKey[] | null>(null)
  const dragOrderRef = useRef<AuxTabKey[] | null>(null)
  // The stored order (as shown) when this drag first moved a tab.
  const dragStartRef = useRef<AuxTabOrder | null>(null)
  const shown = dragOrder ?? tabs

  const handleReorder = useCallback(
    (next: AuxTabKey[]) => {
      dragStartRef.current ??= currentShownOrder(tabs)
      dragOrderRef.current = next
      setDragOrder(next)
    },
    [tabs]
  )

  const handleDragEnd = useCallback(() => {
    const order = dragOrderRef.current
    const start = dragStartRef.current
    dragOrderRef.current = null
    dragStartRef.current = null
    setDragOrder(null)
    // A drag that ends where it started writes nothing — otherwise it would
    // replay its starting order over a reorder made elsewhere meanwhile.
    if (!order || !start || sameAuxTabOrder(order, start)) return
    saveShownOrder(order)
  }, [])

  // Moving a tab re-orders the keyed nodes, and a focused node that React
  // moves in the DOM can drop its focus — which would strand a keyboard user
  // after the first nudge. Put it back once the new order has committed.
  const triggerRefs = useRef(new Map<AuxTabKey, HTMLButtonElement>())
  const pendingFocusRef = useRef<AuxTabKey | null>(null)
  useLayoutEffect(() => {
    const pending = pendingFocusRef.current
    if (!pending) return
    pendingFocusRef.current = null
    const trigger = triggerRefs.current.get(pending)
    if (trigger && document.activeElement !== trigger) trigger.focus()
  }, [shown])

  // Written from the store's current order rather than this render's copy, so
  // two quick presses in a row can't have the second undo the first.
  const move = useCallback(
    (tab: AuxTabKey, delta: -1 | 1) => {
      const current = currentShownOrder(tabs)
      const next = moveAuxTab(current, tab, delta)
      if (next === current) return
      pendingFocusRef.current = tab
      saveShownOrder(next)
    },
    [tabs]
  )

  const setTriggerRef = useCallback(
    (tab: AuxTabKey, node: HTMLButtonElement | null) => {
      if (node) triggerRefs.current.set(tab, node)
      else triggerRefs.current.delete(tab)
    },
    []
  )

  return (
    <TabsPrimitive.List
      data-aux-tab-rail
      className={cn(AUX_RAIL_CLASS, !visible && "hidden")}
    >
      {visible ? (
        <Reorder.Group
          as="div"
          axis="y"
          values={shown as AuxTabKey[]}
          onReorder={handleReorder}
          className="flex flex-col items-center gap-1"
        >
          {shown.map((tab) => (
            <AuxTabRailItem
              key={tab}
              tab={tab}
              label={labelOf(tab)}
              icon={iconOf(tab, "size-4")}
              isFirst={tab === shown[0]}
              isLast={tab === shown[shown.length - 1]}
              selected={tab === activeTab}
              disabledReason={disabledTabs?.get(tab)}
              onReselect={onReselect}
              onMove={move}
              onDragEnd={handleDragEnd}
              setTriggerRef={setTriggerRef}
            />
          ))}
        </Reorder.Group>
      ) : (
        // No Reorder wrapper while hidden: a layout-animated item measured at
        // display:none would fly in from the corner when the rail reappears.
        shown.map((tab) => {
          const label = labelOf(tab)
          return (
            <TabsPrimitive.Trigger
              key={tab}
              value={tab}
              title={label}
              aria-label={label}
              className={AUX_RAIL_TRIGGER_CLASS}
            >
              {iconOf(tab, "size-4")}
            </TabsPrimitive.Trigger>
          )
        })
      )}
    </TabsPrimitive.List>
  )
}

interface AuxTabRailItemProps {
  tab: AuxTabKey
  label: string
  icon: ReactNode
  isFirst: boolean
  isLast: boolean
  selected: boolean
  disabledReason?: string
  onReselect: () => void
  onMove: (tab: AuxTabKey, delta: -1 | 1) => void
  onDragEnd: () => void
  setTriggerRef: (tab: AuxTabKey, node: HTMLButtonElement | null) => void
}

function AuxTabRailItem({
  tab,
  label,
  icon,
  isFirst,
  isLast,
  selected,
  disabledReason,
  onReselect,
  onMove,
  onDragEnd,
  setTriggerRef,
}: AuxTabRailItemProps) {
  const [dragging, setDragging] = useState(false)
  const reselect = useTabReselect(selected, onReselect)
  const triggerRef = useCallback(
    (node: HTMLButtonElement | null) => setTriggerRef(tab, node),
    [setTriggerRef, tab]
  )

  // A drag that sweeps across the panel body (or into the middle column)
  // would otherwise smear a text selection over everything it crosses.
  // Released on drop and on unmount, so a rail torn down mid-drag can't leave
  // the page unselectable.
  const guardHeldRef = useRef(false)
  const releaseGuard = useCallback(() => {
    if (!guardHeldRef.current) return
    guardHeldRef.current = false
    releaseDragSelectionGuard()
  }, [])
  useEffect(() => releaseGuard, [releaseGuard])

  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) {
      return
    }
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return
    // Swallowed at the ends too, so a clamped nudge doesn't fall through to
    // anything else listening for the chord.
    event.preventDefault()
    const delta = event.key === "ArrowUp" ? -1 : 1
    if ((delta < 0 && isFirst) || (delta > 0 && isLast)) return
    onMove(tab, delta)
  }

  return (
    <Reorder.Item
      as="div"
      value={tab}
      // A disabled tab stays put; the others can still move past it.
      drag={disabledReason == null ? "y" : false}
      layout="position"
      whileDrag={WHILE_DRAG}
      onDragStart={() => {
        // Grabbing the selected tab to move it is not a click on it: the
        // release must leave the panel open.
        reselect.cancel()
        if (!guardHeldRef.current) {
          guardHeldRef.current = true
          acquireDragSelectionGuard()
        }
        setDragging(true)
      }}
      onDragEnd={() => {
        releaseGuard()
        setDragging(false)
        onDragEnd()
      }}
      data-aux-tab={tab}
      className={cn(
        "rounded-lg",
        // Lifted while dragged: opaque, so the tabs it passes over don't show
        // through the selected tab's translucent tint.
        dragging && "cursor-grabbing bg-background shadow-md"
      )}
    >
      {/* The press that starts a drag also selects the tab (Radix activates
          on mousedown), the way a browser tab is selected by grabbing it. */}
      <TabsPrimitive.Trigger
        asChild
        ref={triggerRef}
        value={tab}
        disabled={disabledReason != null}
        aria-keyshortcuts={MOVE_KEYS}
        onKeyDown={onKeyDown}
        {...reselect.triggerProps}
      >
        <AuxPanelTabButton label={label} title={disabledReason ?? label}>
          {icon}
        </AuxPanelTabButton>
      </TabsPrimitive.Trigger>
    </Reorder.Item>
  )
}
