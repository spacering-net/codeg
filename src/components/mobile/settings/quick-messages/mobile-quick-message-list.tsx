"use client"

import { useCallback, useState, type PointerEvent, type ReactNode } from "react"
import { ChevronRight, GripVertical, Loader2, Plus, Search } from "lucide-react"
import { Reorder, useDragControls } from "motion/react"
import { useTranslations } from "next-intl"

import type { QuickMessagesParts } from "@/components/settings/quick-messages/quick-messages-parts"
import { Input } from "@/components/ui/input"
import type { QuickMessage } from "@/lib/types"
import { cn } from "@/lib/utils"

import { MOBILE_ICON, MOBILE_ICON_BUTTON } from "../../mobile-metrics"
import { MobileSettingsBar } from "../mobile-settings-bar"

/** A word-labelled button in the header ("Edit order", "Done"). */
const HEADER_TEXT_BUTTON =
  "inline-flex h-10 shrink-0 items-center rounded-4xl px-3 text-sm font-medium text-foreground hover:bg-muted active:bg-muted disabled:pointer-events-none disabled:opacity-50"

const ROW = "flex min-h-14 w-full items-center gap-3 px-4 py-2.5 text-start"

function MessageText({ message }: { message: QuickMessage }) {
  const t = useTranslations("QuickMessagesSettings")
  return (
    <span className="min-w-0 flex-1">
      <span className="block truncate text-sm font-medium">
        {message.title || (
          <span className="italic text-muted-foreground">{t("untitled")}</span>
        )}
      </span>
      {message.content ? (
        <span className="mt-0.5 block truncate text-xs text-muted-foreground">
          {message.content}
        </span>
      ) : null}
    </span>
  )
}

/** A row while the order is edited: dragged by its handle at the end, a
 *  thumb's width; the row itself opens nothing. */
function OrderRow({
  message,
  busy,
  onDragEnd,
}: {
  message: QuickMessage
  busy: boolean
  onDragEnd: () => void
}) {
  const t = useTranslations("QuickMessagesSettings")
  const dragControls = useDragControls()
  const startDrag = useCallback(
    (event: PointerEvent<HTMLButtonElement>) => {
      event.preventDefault()
      dragControls.start(event)
    },
    [dragControls]
  )
  return (
    <Reorder.Item
      as="li"
      value={message}
      data-quick-message-id={message.id}
      drag={busy ? false : "y"}
      dragListener={false}
      dragControls={dragControls}
      dragMomentum={false}
      layout="position"
      onDragEnd={onDragEnd}
      className="flex min-h-14 items-center gap-2 bg-background py-1.5 ps-4 pe-1.5"
    >
      <MessageText message={message} />
      <button
        type="button"
        className="flex size-11 shrink-0 touch-none cursor-grab items-center justify-center rounded-4xl text-muted-foreground active:cursor-grabbing active:bg-muted disabled:opacity-50"
        aria-label={t("actions.dragSortMessage", {
          name: message.title || t("untitled"),
        })}
        onPointerDown={startDrag}
        disabled={busy}
      >
        <GripVertical className="size-5" aria-hidden />
      </button>
    </Reorder.Item>
  )
}

/**
 * The quick messages on the phone: one row each, opening its editor
 * (`parts.select`); "+" makes a new one and opens it. The order is edited
 * in a mode of its own ("Edit order" / "Done"), where each row is dragged by
 * a handle at its end and a tap opens nothing; outside it there are no
 * handles to catch a scroll.
 */
export function MobileQuickMessageList({
  parts,
  title,
  onBack,
}: {
  parts: QuickMessagesParts
  title: string
  onBack: () => void
}) {
  const t = useTranslations("QuickMessagesSettings")
  const [ordering, setOrdering] = useState(false)
  const { messages, filtered, search, reorder } = parts
  const canOrder = messages.length > 1

  const finishOrdering = () => {
    reorder.commit()
    setOrdering(false)
  }

  const actions = ordering ? (
    <button
      type="button"
      className={HEADER_TEXT_BUTTON}
      onClick={finishOrdering}
    >
      {t("actions.doneOrder")}
    </button>
  ) : (
    <>
      {canOrder ? (
        <button
          type="button"
          className={HEADER_TEXT_BUTTON}
          onClick={() => setOrdering(true)}
        >
          {t("actions.editOrder")}
        </button>
      ) : null}
      <button
        type="button"
        className={MOBILE_ICON_BUTTON}
        aria-label={t("actions.new")}
        onClick={parts.create}
        disabled={parts.creating}
      >
        {parts.creating ? (
          <Loader2 className={cn(MOBILE_ICON, "animate-spin")} aria-hidden />
        ) : (
          <Plus className={MOBILE_ICON} aria-hidden />
        )}
      </button>
    </>
  )

  let list: ReactNode
  if (messages.length === 0) {
    list = (
      <p className="px-4 py-10 text-center text-sm text-muted-foreground">
        {t("emptyList")}
      </p>
    )
  } else if (ordering) {
    list = (
      <Reorder.Group
        as="ul"
        axis="y"
        values={messages}
        onReorder={reorder.preview}
        className="divide-y divide-border/50 border-y border-border/50"
      >
        {messages.map((m) => (
          <OrderRow
            key={m.id}
            message={m}
            busy={reorder.busy}
            onDragEnd={reorder.commit}
          />
        ))}
      </Reorder.Group>
    )
  } else if (filtered.length === 0) {
    list = (
      <p className="px-4 py-10 text-center text-sm text-muted-foreground">
        {t("noMatch")}
      </p>
    )
  } else {
    list = (
      <ul className="divide-y divide-border/50 border-y border-border/50">
        {filtered.map((m) => (
          <li key={m.id}>
            <button
              type="button"
              className={cn(ROW, "hover:bg-muted/60 active:bg-muted/60")}
              data-quick-message-id={m.id}
              onClick={() => parts.select(m.id)}
            >
              <MessageText message={m} />
              <ChevronRight
                aria-hidden
                className="size-4 shrink-0 text-muted-foreground rtl:rotate-180"
              />
            </button>
          </li>
        ))}
      </ul>
    )
  }

  return (
    <>
      <MobileSettingsBar title={title} onBack={onBack} actions={actions} />
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain">
        <div className="space-y-3 px-4 pt-3 pb-3">
          <p className="text-xs text-muted-foreground">{t("description")}</p>
          {parts.error}
          {!ordering && messages.length > 0 ? (
            <div className="relative">
              <Search
                aria-hidden
                className="pointer-events-none absolute start-3 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
              />
              <Input
                type="search"
                value={search.query}
                onChange={(event) => search.setQuery(event.target.value)}
                placeholder={t("searchPlaceholder")}
                aria-label={t("searchPlaceholder")}
                className="h-10 ps-9"
              />
            </div>
          ) : null}
        </div>
        {list}
      </div>
    </>
  )
}
