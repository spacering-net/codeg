import type { ReactNode } from "react"

/** What a drag of a list's rows fires, handed to the test: jsdom does no
 *  layout, so motion never sees a dragged row pass another. */
export const drag: {
  reorder: ((next: string[]) => void) | null
  drop: (() => void) | null
} = { reorder: null, drop: null }

const MOTION_ONLY = new Set([
  "as",
  "axis",
  "values",
  "onReorder",
  "value",
  "drag",
  "dragListener",
  "dragControls",
  "dragMomentum",
  "layout",
  "layoutDependency",
  "onDragEnd",
])

type Props = Record<string, unknown> & { children?: ReactNode }

const domProps = (props: Props) =>
  Object.fromEntries(
    Object.entries(props).filter(([key]) => !MOTION_ONLY.has(key))
  )

/** Stands in for these parts of `motion/react`: they render the rows. */
export const motionStandIn = {
  Reorder: {
    Group: (props: Props) => {
      drag.reorder = props.onReorder as (next: string[]) => void
      return <ul {...domProps(props)}>{props.children}</ul>
    },
    Item: (props: Props) => {
      drag.drop = props.onDragEnd as () => void
      return <li {...domProps(props)}>{props.children}</li>
    },
  },
  useDragControls: () => ({ start: () => {} }),
}
