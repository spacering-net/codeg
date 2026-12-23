"use client"

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type PointerEvent,
} from "react"
import {
  wheelZoomFactor,
  zoomAroundPoint,
  type Point,
  type Size,
} from "@/components/ai-elements/mermaid-view"

/** Farther than this, a press is a drag and not a tap. */
const DRAG_SLOP_PX = 6
const MIN_MAX_SCALE = 5
const DOUBLE_TAP_SCALE = 2.5

/** `scale` over the size the picture is laid out at (1: all of it in view);
 *  `x`/`y` how far its centre is moved from the frame's. */
export interface PictureView {
  scale: number
  x: number
  y: number
  /** Eased into, for a jump; a gesture is followed as it goes. */
  eased: boolean
}

export interface PictureGeometry {
  /** The picture as laid out, at scale 1. */
  picture: Size
  naturalWidth: number
  /** The room it is shown in, on whose centre it is laid out. */
  frame: Size
}

const WHOLE: PictureView = { scale: 1, x: 0, y: 0, eased: false }

/** Up to twice the picture's own pixels: a long screenshot, laid out a sliver
 *  wide, takes far more than a photo to be read. */
export function maxScale({ picture, naturalWidth }: PictureGeometry): number {
  if (picture.width <= 0) return MIN_MAX_SCALE
  return Math.max(MIN_MAX_SCALE, (2 * naturalWidth) / picture.width)
}

/** What a double tap zooms to: at least the frame's full width. */
export function doubleTapScale(geometry: PictureGeometry): number {
  const { picture, frame } = geometry
  const fill = picture.width > 0 ? frame.width / picture.width : 1
  return Math.min(maxScale(geometry), Math.max(DOUBLE_TAP_SCALE, fill))
}

/** `view` with its scale in range, and no edge of the picture drawn further in
 *  than it has to be: centred along a side that fits. */
export function clampView(
  view: PictureView,
  geometry: PictureGeometry
): PictureView {
  const { picture, frame } = geometry
  const scale = Math.min(maxScale(geometry), Math.max(1, view.scale))
  const clamp = (offset: number, size: number, room: number) => {
    const limit = (size * scale - room) / 2
    if (limit <= 0) return 0
    return Math.min(limit, Math.max(-limit, offset))
  }
  return {
    ...view,
    scale,
    x: clamp(view.x, picture.width, frame.width),
    y: clamp(view.y, picture.height, frame.height),
  }
}

/** `view` scaled by `factor` with what is under `point` (from the frame's
 *  centre) kept there. */
export function zoomView(
  view: PictureView,
  factor: number,
  point: Point,
  geometry: PictureGeometry
): PictureView {
  const scale = Math.min(maxScale(geometry), Math.max(1, view.scale * factor))
  const offset = zoomAroundPoint({
    zoom: view.scale,
    nextZoom: scale,
    offset: view,
    point,
  })
  return clampView({ ...offset, scale, eased: false }, geometry)
}

function centreAndSpread(points: Point[]) {
  const x = points.reduce((sum, p) => sum + p.x, 0) / points.length
  const y = points.reduce((sum, p) => sum + p.y, 0) / points.length
  const [a, b] = points
  return { x, y, spread: b ? Math.hypot(a.x - b.x, a.y - b.y) : 0 }
}

/**
 * Zooms a picture laid out in the middle of `frame`'s content box: two fingers
 * or the wheel, `toggle` for a double tap, one finger or the mouse to move it
 * once it is larger. It starts whole, and is whole again after the window
 * changes size (a turned phone).
 *
 * The frame needs `touch-action: none`, or the browser takes the gestures.
 */
export function usePictureZoom() {
  const [frame, frameRef] = useState<HTMLElement | null>(null)
  const pictureRef = useRef<HTMLImageElement>(null)
  const [view, setView] = useState(WHOLE)
  const pointers = useRef(new Map<number, Point>())
  const pressedAt = useRef<Point>({ x: 0, y: 0 })
  const dragged = useRef(false)

  const measure = useCallback(() => {
    const picture = pictureRef.current
    if (!frame || !picture) return null
    const rect = frame.getBoundingClientRect()
    const style = getComputedStyle(frame)
    const [top, right, bottom, left] = [
      style.paddingTop,
      style.paddingRight,
      style.paddingBottom,
      style.paddingLeft,
    ].map((value) => Number.parseFloat(value) || 0)
    const width = rect.width - left - right
    const height = rect.height - top - bottom
    const geometry: PictureGeometry = {
      picture: { width: picture.offsetWidth, height: picture.offsetHeight },
      naturalWidth: picture.naturalWidth,
      frame: { width, height },
    }
    const centre = {
      x: rect.left + left + width / 2,
      y: rect.top + top + height / 2,
    }
    return { geometry, centre }
  }, [frame])

  useEffect(() => {
    if (!frame) return
    let last = -Infinity
    const onWheel = (event: WheelEvent) => {
      event.preventDefault()
      const factor = wheelZoomFactor(event, event.timeStamp - last)
      last = event.timeStamp
      const box = measure()
      if (!box) return
      const point = {
        x: event.clientX - box.centre.x,
        y: event.clientY - box.centre.y,
      }
      setView((v) => zoomView(v, factor, point, box.geometry))
    }
    const onResize = () => setView(WHOLE)
    // Not React's `onWheel`, which is passive: a pinch on a trackpad would
    // zoom the page as well.
    frame.addEventListener("wheel", onWheel, { passive: false })
    window.addEventListener("resize", onResize)
    return () => {
      frame.removeEventListener("wheel", onWheel)
      window.removeEventListener("resize", onResize)
    }
  }, [frame, measure])

  /** Between the whole picture and a closer look at what is at the point. */
  const toggle = useCallback(
    (clientX: number, clientY: number) => {
      const box = measure()
      if (!box) return
      const point = { x: clientX - box.centre.x, y: clientY - box.centre.y }
      setView((v) => ({
        ...(v.scale > 1
          ? WHOLE
          : zoomView(v, doubleTapScale(box.geometry), point, box.geometry)),
        eased: true,
      }))
    },
    [measure]
  )

  const onPointerDown = (event: PointerEvent<HTMLElement>) => {
    // Not a press in a menu, which reaches here through React's tree only.
    if (!event.currentTarget.contains(event.target as Node)) return
    if (event.pointerType === "mouse" && event.button !== 0) return
    if (event.isPrimary) {
      // The first finger down: whatever is still held is one whose end was
      // never told.
      pointers.current.clear()
      dragged.current = false
      pressedAt.current = { x: event.clientX, y: event.clientY }
    }
    pointers.current.set(event.pointerId, {
      x: event.clientX,
      y: event.clientY,
    })
    if (pointers.current.size > 1) dragged.current = true
  }

  const onPointerMove = (event: PointerEvent<HTMLElement>) => {
    const held = pointers.current
    if (!held.has(event.pointerId)) return
    if (event.pointerType === "mouse" && event.buttons === 0) {
      held.delete(event.pointerId)
      return
    }
    const at = { x: event.clientX, y: event.clientY }
    if (!dragged.current) {
      const from = pressedAt.current
      if (Math.hypot(at.x - from.x, at.y - from.y) < DRAG_SLOP_PX) return
      dragged.current = true
      // Only now: captured from the press on, a click would land on the frame
      // and not on the picture.
      if (event.pointerType === "mouse") {
        event.currentTarget.setPointerCapture(event.pointerId)
      }
    }
    const before = centreAndSpread([...held.values()].slice(0, 2))
    held.set(event.pointerId, at)
    const after = centreAndSpread([...held.values()].slice(0, 2))
    const box = measure()
    if (!box) return
    const factor =
      before.spread > 0 && after.spread > 0 ? after.spread / before.spread : 1
    const point = { x: before.x - box.centre.x, y: before.y - box.centre.y }
    setView((v) => {
      const zoomed = zoomView(v, factor, point, box.geometry)
      return clampView(
        {
          ...zoomed,
          x: zoomed.x + after.x - before.x,
          y: zoomed.y + after.y - before.y,
        },
        box.geometry
      )
    })
  }

  const onPointerEnd = (event: PointerEvent<HTMLElement>) => {
    pointers.current.delete(event.pointerId)
  }

  return {
    view,
    frameRef,
    pictureRef,
    toggle,
    /** Whether the last press moved the picture, or pinched it: the click that
     *  may follow is not a tap. */
    wasDragged: () => dragged.current,
    // The press in the capture phase: the picture's own menu keeps a touch
    // from bubbling (`ImageActions`).
    frameProps: {
      onPointerDownCapture: onPointerDown,
      onPointerMove,
      onPointerUp: onPointerEnd,
      onPointerCancel: onPointerEnd,
    },
  }
}
