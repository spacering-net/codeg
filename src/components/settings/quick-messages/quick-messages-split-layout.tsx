"use client"

import {
  useCallback,
  useEffect,
  useState,
  type PointerEvent,
  type ReactNode,
} from "react"
import { GripVertical, Loader2, Plus } from "lucide-react"
import { Reorder, useDragControls } from "motion/react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable"
import type { QuickMessage } from "@/lib/types"
import { cn } from "@/lib/utils"

import type { QuickMessagesParts } from "./quick-messages-parts"

const LEFT_MIN_WIDTH = 280
const RIGHT_MIN_WIDTH = 420

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value))
}

function toPercent(pixels: number, totalPixels: number): number {
  if (totalPixels <= 0) return 0
  return (pixels / totalPixels) * 100
}

/** The page while its list loads. */
export function QuickMessagesLoading() {
  const t = useTranslations("QuickMessagesSettings")
  return (
    <div className="h-full flex items-center justify-center text-sm text-muted-foreground">
      <Loader2 className="h-4 w-4 mr-2 animate-spin" />
      {t("loading")}
    </div>
  )
}

interface QuickMessageReorderItemProps {
  message: QuickMessage
  selected: boolean
  reordering: boolean
  onSelect: (id: number) => void
  onDragStart: () => void
  onDragEnd: () => void
  children: (
    startDrag: (event: PointerEvent<HTMLButtonElement>) => void
  ) => ReactNode
}

function QuickMessageReorderItem({
  message,
  selected,
  reordering,
  onSelect,
  onDragStart,
  onDragEnd,
  children,
}: QuickMessageReorderItemProps) {
  const dragControls = useDragControls()

  const startDrag = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      event.preventDefault()
      event.stopPropagation()
      dragControls.start(event)
    },
    [dragControls]
  )

  return (
    <Reorder.Item
      as="section"
      value={message}
      data-quick-message-id={message.id}
      drag={reordering ? false : "y"}
      dragListener={false}
      dragControls={dragControls}
      dragMomentum={false}
      layout="position"
      className={cn(
        "rounded-lg border bg-card p-2.5 transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/40",
        selected && "border-primary/60 bg-primary/5"
      )}
      tabIndex={0}
      onDragStart={onDragStart}
      onDragEnd={onDragEnd}
      onClick={() => onSelect(message.id)}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) return
        if (event.key !== "Enter" && event.key !== " ") return
        event.preventDefault()
        onSelect(message.id)
      }}
    >
      {children(startDrag)}
    </Reorder.Item>
  )
}

/** The desktop's quick messages: the list and the selected message's editor
 *  side by side, the split between them dragged to taste. */
function QuickMessagesSplitLayout({ parts }: { parts: QuickMessagesParts }) {
  const t = useTranslations("QuickMessagesSettings")
  const {
    messages,
    filtered: filteredMessages,
    selectedId,
    reorder,
    search,
  } = parts

  // Measured from the box once it is there (a callback ref: the box is not
  // rendered while the list loads).
  const [panelContainer, setPanelContainer] = useState<HTMLDivElement | null>(
    null
  )
  const [panelContainerWidth, setPanelContainerWidth] = useState(0)

  useEffect(() => {
    const container = panelContainer
    if (!container) return
    const updateWidth = (next: number) => {
      setPanelContainerWidth((prev) =>
        Math.abs(prev - next) < 1 ? prev : next
      )
    }
    updateWidth(container.getBoundingClientRect().width)
    const observer = new ResizeObserver((entries) => {
      updateWidth(
        entries[0]?.contentRect.width ?? container.getBoundingClientRect().width
      )
    })
    observer.observe(container)
    return () => {
      observer.disconnect()
    }
  }, [panelContainer])

  const safeContainerWidth =
    panelContainerWidth > 0 ? panelContainerWidth : 1200
  const leftMinSize = clamp(
    toPercent(LEFT_MIN_WIDTH, safeContainerWidth),
    5,
    95
  )
  const rightMinSize = clamp(
    toPercent(RIGHT_MIN_WIDTH, safeContainerWidth),
    5,
    95
  )
  const leftMaxSize = Math.max(leftMinSize, 100 - rightMinSize)

  return (
    <div className="h-full flex flex-col p-3 md:p-4">
      {parts.header}

      {parts.error}

      <div ref={setPanelContainer} className="flex-1 min-h-0 min-w-0">
        <ResizablePanelGroup
          direction="horizontal"
          className="h-full min-h-0 min-w-0"
        >
          <ResizablePanel
            defaultSize={34}
            minSize={leftMinSize}
            maxSize={leftMaxSize}
          >
            <div className="min-h-0 h-full min-w-0 rounded-lg border bg-card flex flex-col overflow-hidden lg:rounded-r-none">
              <div className="border-b p-3 space-y-2.5">
                <div className="flex items-center gap-2">
                  <Input
                    value={search.query}
                    onChange={(event) => search.setQuery(event.target.value)}
                    placeholder={t("searchPlaceholder")}
                  />
                  <Button
                    size="sm"
                    onClick={parts.create}
                    disabled={parts.creating}
                  >
                    {parts.creating ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Plus className="h-3.5 w-3.5" />
                    )}
                    {t("actions.new")}
                  </Button>
                </div>
              </div>

              {filteredMessages.length === 0 ? (
                <div className="flex-1 flex items-center justify-center text-xs text-muted-foreground px-4 text-center">
                  {messages.length === 0
                    ? t("emptyList")
                    : t("searchPlaceholder")}
                </div>
              ) : (
                <Reorder.Group
                  as="div"
                  axis="y"
                  values={messages}
                  onReorder={reorder.preview}
                  className="flex-1 min-h-0 overflow-y-auto space-y-2 p-2"
                >
                  {filteredMessages.map((m) => (
                    <QuickMessageReorderItem
                      key={m.id}
                      message={m}
                      selected={selectedId === m.id}
                      reordering={reorder.busy}
                      onSelect={parts.select}
                      onDragStart={() => {
                        /* no-op: list re-render handles dragging state */
                      }}
                      onDragEnd={reorder.commit}
                    >
                      {(startDrag) => (
                        <div className="flex items-center gap-2 overflow-hidden">
                          <button
                            type="button"
                            className="touch-none text-muted-foreground cursor-grab active:cursor-grabbing rounded p-0.5 hover:bg-muted"
                            title={t("actions.dragSort")}
                            aria-label={t("actions.dragSortMessage", {
                              name: m.title || t("untitled"),
                            })}
                            onPointerDown={startDrag}
                            onClick={(event) => event.stopPropagation()}
                            disabled={reorder.busy}
                          >
                            <GripVertical className="h-3.5 w-3.5" />
                          </button>
                          <div className="min-w-0 flex-1">
                            <div className="text-sm font-medium truncate">
                              {m.title || (
                                <span className="italic text-muted-foreground">
                                  {t("untitled")}
                                </span>
                              )}
                            </div>
                            {m.content && (
                              <div className="text-2xs text-muted-foreground truncate mt-0.5">
                                {m.content}
                              </div>
                            )}
                          </div>
                        </div>
                      )}
                    </QuickMessageReorderItem>
                  ))}
                </Reorder.Group>
              )}
            </div>
          </ResizablePanel>

          <ResizableHandle withHandle />

          <ResizablePanel defaultSize={66} minSize={rightMinSize}>
            <div className="h-full flex-1 min-h-0 min-w-0 rounded-lg border bg-card overflow-hidden lg:rounded-l-none lg:border-l-0">
              {parts.editor ?? (
                <div className="h-full flex items-center justify-center text-xs text-muted-foreground">
                  {t("emptySelection")}
                </div>
              )}
            </div>
          </ResizablePanel>
        </ResizablePanelGroup>
      </div>

      {parts.dialogs}
    </div>
  )
}

/** The default layout of `QuickMessagesSettings` (`renderLayout`). */
export function renderQuickMessagesSplitLayout(
  parts: QuickMessagesParts
): ReactNode {
  if (parts.loading) return <QuickMessagesLoading />
  return <QuickMessagesSplitLayout parts={parts} />
}
