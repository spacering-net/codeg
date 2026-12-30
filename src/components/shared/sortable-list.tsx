"use client"

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
} from "react"
import { Reorder, useDragControls } from "motion/react"
import { GripVertical } from "lucide-react"

import { cn } from "@/lib/utils"

/** How long the rows may still slide into place once one was let go. */
const SETTLE_MS = 300

interface Held {
  /** The row in hand, or still sliding into its place; `null`: none. */
  id: string | null
  grab: (id: string) => void
}

const HeldContext = createContext<Held>({ id: null, grab: () => {} })

/**
 * Rows that are dragged by a handle into an order.
 *
 * They only slide while one of them is dragged. Motion would otherwise animate
 * a row to wherever any render of the list finds it: the page above it grows a
 * line, the window gets narrower, an agent's state arrives, and the rows trail
 * behind everything around them. So a row counts as draggable, and is
 * measured, from the moment its handle is pressed until it has settled.
 */
export function SortableList<Id extends string>({
  order,
  onReorder,
  className,
  children,
  "aria-label": label,
}: {
  /** The rows' ids, in the order they are shown in. */
  order: Id[]
  /** The order a drag has reached; the row's `onDrop` ends it. */
  onReorder: (order: Id[]) => void
  className?: string
  children: ReactNode
  "aria-label"?: string
}) {
  const [id, setId] = useState<string | null>(null)
  const settling = useRef<ReturnType<typeof setTimeout>>(undefined)
  useEffect(() => () => clearTimeout(settling.current), [])

  const grab = useCallback((next: string) => {
    clearTimeout(settling.current)
    setId(next)
    const release = () => {
      window.removeEventListener("pointerup", release)
      window.removeEventListener("pointercancel", release)
      // Motion takes the row to its place after this event, and only one that
      // is still draggable.
      clearTimeout(settling.current)
      settling.current = setTimeout(() => setId(null), SETTLE_MS)
    }
    window.addEventListener("pointerup", release)
    window.addEventListener("pointercancel", release)
  }, [])
  const held = useMemo(() => ({ id, grab }), [grab, id])

  return (
    <HeldContext value={held}>
      <Reorder.Group
        as="ul"
        axis="y"
        values={order}
        onReorder={onReorder}
        aria-label={label}
        className={className}
      >
        {children}
      </Reorder.Group>
    </HeldContext>
  )
}

/**
 * One row of a {@link SortableList}. `data-held` marks the one in hand, which
 * passes over the others: give it a background of its own.
 */
export function SortableItem({
  id,
  handle,
  onDrop,
  onMove,
  className,
  children,
  ...data
}: {
  id: string
  /** What its handle is called; `null`: there is nothing to sort it among. */
  handle: { label: string; title: string } | null
  onDrop: () => void
  /** The handle's arrow keys: one up (-1) or down (1). */
  onMove: (step: 1 | -1) => void
  className?: string
  /** The row, given its handle. */
  children: (handle: ReactNode) => ReactNode
}) {
  const controls = useDragControls()
  const held = useContext(HeldContext)
  const start = (event: PointerEvent<HTMLButtonElement>) => {
    event.preventDefault()
    held.grab(id)
    controls.start(event)
  }
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return
    event.preventDefault()
    onMove(event.key === "ArrowUp" ? -1 : 1)
  }
  return (
    <Reorder.Item
      as="li"
      value={id}
      drag={held.id === null ? false : "y"}
      dragListener={false}
      dragControls={controls}
      dragMomentum={false}
      layout="position"
      layoutDependency={held.id !== null}
      onDragEnd={onDrop}
      data-held={held.id === id || undefined}
      className={cn("relative", className)}
      {...data}
    >
      {children(
        handle ? (
          <button
            type="button"
            title={handle.title}
            aria-label={handle.label}
            onPointerDown={start}
            onKeyDown={onKeyDown}
            className="relative z-10 -mx-1 inline-flex h-7 w-6 shrink-0 cursor-grab touch-none items-center justify-center rounded text-muted-foreground/60 outline-none after:absolute after:-inset-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 active:cursor-grabbing"
          >
            <GripVertical className="size-4" aria-hidden />
          </button>
        ) : null
      )}
    </Reorder.Item>
  )
}
