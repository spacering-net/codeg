"use client"

import {
  useEffect,
  useRef,
  type MouseEvent,
  type ReactNode,
  type RefObject,
} from "react"
import { Dialog as DialogPrimitive } from "radix-ui"
import { Copy, Download, X } from "lucide-react"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useHistoryBackDismiss } from "@/hooks/use-history-back-dismiss"
import { usePictureZoom } from "@/hooks/use-picture-zoom"
import { cn } from "@/lib/utils"

interface ImagePreviewDialogProps {
  src: string
  alt: string
  open: boolean
  onOpenChange: (open: boolean) => void
  /**
   * When provided, render a download icon button next to the close button.
   * The handler is invoked on click; the dialog stays open so the caller
   * can show its own progress/toast feedback.
   */
  onDownload?: () => void
  downloadLabel?: string
  onCopy?: () => void
  copyLabel?: string
  /**
   * Wrap the image element — used to hang a right-click menu off it, so the
   * blown-up picture offers the same actions as its thumbnail did. A render
   * prop keeps this ui/ component free of message-specific imports.
   */
  renderImage?: (image: ReactNode) => ReactNode
}

/** How long a tap on the picture waits for a second one. */
const DOUBLE_TAP_MS = 300

/**
 * A picture at full size, over everything. Two fingers, the wheel or a double
 * tap zoom it, and a drag moves it once it is larger (`usePictureZoom`).
 *
 * The page is drawn under the phone's status bar and home indicator, where a
 * tap does not reach it, so the buttons keep clear of both (`--safe-*`, zero
 * on a desktop). In the phone UI the picture is also laid out below the
 * buttons, and a tap on it closes the preview as one beside it does: an upright
 * picture leaves next to nothing beside it to tap. A back closes the preview,
 * not the screen it was opened from.
 */
function ImagePreviewDialog(props: ImagePreviewDialogProps) {
  const { open, onOpenChange } = props
  useHistoryBackDismiss(open, () => onOpenChange(false))
  // The picture's own menu, open over the preview, takes the preview out of
  // reach (Radix sets `pointer-events: none` on it), so a press that puts the
  // menu away lands on the overlay behind. By the time its click comes the menu
  // is gone and the click finds the preview: it is not one for the preview.
  const pressedOverlayRef = useRef(false)
  return (
    <DialogPrimitive.Root open={open} onOpenChange={onOpenChange}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay
          onPointerDown={() => {
            pressedOverlayRef.current = true
          }}
          className={cn(
            "data-open:animate-in data-closed:animate-out data-closed:fade-out-0 data-open:fade-in-0",
            "fixed inset-0 z-50 bg-black/80 duration-100 supports-backdrop-filter:backdrop-blur-xs"
          )}
        />
        {/* No `key` here: the portal mounts each of its children by itself, and
            one that is new on opening goes in at once, ahead of the overlay,
            which would then cover it. */}
        <PreviewContent {...props} pressedOverlayRef={pressedOverlayRef} />
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  )
}

type PreviewContentProps = ImagePreviewDialogProps & {
  pressedOverlayRef: RefObject<boolean>
}

/** Mounted only while open, and anew for another picture: each opens whole. */
function PreviewContent(props: PreviewContentProps) {
  return <PicturePreview key={props.src} {...props} />
}

function PicturePreview({
  src,
  alt,
  onOpenChange,
  onDownload,
  downloadLabel,
  onCopy,
  copyLabel,
  renderImage,
  pressedOverlayRef,
}: PreviewContentProps) {
  const mobileUi = useMobileUi()
  const { view, frameRef, pictureRef, frameProps, toggle, wasDragged } =
    usePictureZoom()
  const lastTapRef = useRef(-Infinity)
  const closeTimerRef = useRef<ReturnType<typeof setTimeout>>(undefined)
  useEffect(() => () => clearTimeout(closeTimerRef.current), [])

  const onClick = (event: MouseEvent<HTMLDivElement>) => {
    const forMenu =
      pressedOverlayRef.current ||
      // The click that ends the long press which opened the menu.
      event.currentTarget.style.pointerEvents === "none"
    pressedOverlayRef.current = false
    if (forMenu || wasDragged()) return
    if (event.target !== pictureRef.current) {
      onOpenChange(false)
      return
    }
    clearTimeout(closeTimerRef.current)
    const sinceLastTap = event.timeStamp - lastTapRef.current
    if (sinceLastTap < DOUBLE_TAP_MS) {
      lastTapRef.current = -Infinity
      toggle(event.clientX, event.clientY)
      return
    }
    lastTapRef.current = event.timeStamp
    if (mobileUi) {
      closeTimerRef.current = setTimeout(
        () => onOpenChange(false),
        DOUBLE_TAP_MS
      )
    }
  }

  const buttonClass = cn(
    "rounded-4xl bg-background/60 text-foreground/80 hover:bg-background/80 hover:text-foreground",
    mobileUi ? "p-3" : "p-1.5"
  )
  const zoomed = view.scale > 1
  const image = src ? (
    /* eslint-disable-next-line @next/next/no-img-element */
    <img
      ref={pictureRef}
      src={src}
      alt={alt}
      // A drag moves a zoomed picture; the browser's own would carry it off.
      draggable={zoomed ? false : undefined}
      style={{
        transform:
          zoomed || view.eased
            ? `translate(${view.x}px, ${view.y}px) scale(${view.scale})`
            : undefined,
      }}
      className={cn(
        "rounded-lg object-contain select-none",
        view.eased &&
          "transition-transform duration-200 motion-reduce:transition-none",
        zoomed ? "cursor-grab active:cursor-grabbing" : "cursor-zoom-in",
        mobileUi
          ? "max-h-[calc(100dvh-var(--safe-top,0px)-var(--safe-bottom,0px)-4.25rem)] max-w-[calc(100vw-var(--safe-left,0px)-var(--safe-right,0px)-1rem)]"
          : "max-h-[90vh] max-w-[90vw]"
      )}
    />
  ) : null
  return (
    <DialogPrimitive.Content
      ref={frameRef}
      className={cn(
        "fixed inset-0 z-50 flex touch-none items-center justify-center overflow-hidden outline-none",
        // Above the picture, the row of buttons: 0.5rem, 2.75rem, 0.5rem.
        mobileUi &&
          "pt-[calc(var(--safe-top,0px)+3.75rem)] pr-[calc(var(--safe-right,0px)+0.5rem)] pb-[calc(var(--safe-bottom,0px)+0.5rem)] pl-[calc(var(--safe-left,0px)+0.5rem)]"
      )}
      aria-describedby={undefined}
      // It covers the screen and closes on its own clicks; a press outside it is
      // one for a layer above, the picture's menu.
      onPointerDownOutside={(event) => event.preventDefault()}
      {...frameProps}
      onPointerDownCapture={(event) => {
        pressedOverlayRef.current = false
        // Perhaps the second tap, or a drag: its own click decides.
        clearTimeout(closeTimerRef.current)
        frameProps.onPointerDownCapture(event)
      }}
      onClick={onClick}
    >
      <DialogPrimitive.Title className="sr-only">{alt}</DialogPrimitive.Title>
      <div
        className={cn(
          "absolute z-10 flex items-center gap-2",
          mobileUi
            ? "top-[calc(var(--safe-top,0px)+0.5rem)] right-[calc(var(--safe-right,0px)+0.5rem)]"
            : "top-[calc(var(--safe-top,0px)+1rem)] right-[calc(var(--safe-right,0px)+1rem)]"
        )}
      >
        {onCopy && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation()
              onCopy()
            }}
            className={buttonClass}
            aria-label={copyLabel ?? "Copy image"}
            title={copyLabel ?? "Copy image"}
          >
            <Copy className="h-5 w-5" />
          </button>
        )}
        {onDownload && (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation()
              onDownload()
            }}
            className={buttonClass}
            aria-label={downloadLabel ?? "Download"}
            title={downloadLabel ?? "Download"}
          >
            <Download className="h-5 w-5" />
          </button>
        )}
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation()
            onOpenChange(false)
          }}
          className={buttonClass}
          aria-label="Close"
        >
          <X className="h-5 w-5" />
        </button>
      </div>
      {image && (renderImage ? renderImage(image) : image)}
    </DialogPrimitive.Content>
  )
}

export { ImagePreviewDialog }
