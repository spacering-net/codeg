"use client"

import {
  memo,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type RefObject,
} from "react"
import { ChevronDown, ChevronUp, Loader2, X } from "lucide-react"
import { useTranslations } from "next-intl"
import {
  ConversationFinder,
  findInShown,
  type FindState,
} from "@/components/message/conversation-finder"
import { useConversationFind } from "@/components/message/use-conversation-find"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { cn } from "@/lib/utils"
import type { JumpTarget } from "@/stores/conversation-jump-store"
import type { ConversationRuntimeState } from "@/stores/conversation-runtime/shape"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

const ICON_BTN =
  "flex h-6 w-6 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-primary/8 hover:text-foreground disabled:pointer-events-none disabled:opacity-40"

interface ConversationFindProps {
  conversationId: number
  /** The row the conversation is stored in; null for a draft, which has
   *  nothing to look through. */
  rowId: number | null
  /** Of the conversations side by side, the one that is used. */
  active: boolean
  /** Its tab is on screen. */
  shown: boolean
  goTo: (target: JumpTarget) => () => void
  /** The bar, while it is open: it lies over the thread. */
  barRef: RefObject<HTMLDivElement | null>
}

/**
 * ⌘F in a conversation: a bar over the corner of its thread, which goes from
 * one message that has the words to the next. The phone's page goes without:
 * there is no such key there.
 */
export const ConversationFind = memo(function ConversationFind(
  props: ConversationFindProps
) {
  const { conversationId, rowId } = props
  const phone = useMobileUi()
  if (phone || rowId === null) return null
  // Another conversation in the same view starts with the bar closed.
  return (
    <FindInConversation
      key={`${conversationId}:${rowId}`}
      {...props}
      rowId={rowId}
    />
  )
})

function FindInConversation({
  active,
  shown,
  ...bar
}: ConversationFindProps & { rowId: number }) {
  const { asked, close } = useConversationFind({ active, shown })
  if (asked === 0) return null
  return <ConversationFindBar {...bar} asked={asked} onClose={close} />
}

/** The turn that ended last, or null: another one means there is more to look
 *  through. Neither a reply coming in nor older turns paged in change it. */
function lastEnded(
  state: ConversationRuntimeState,
  conversationId: number
): string | null {
  const turns =
    state.byConversationId.get(conversationId)?.transcript?.turns ?? []
  for (let i = turns.length - 1; i >= 0; i -= 1) {
    const { turn_id, attempt, stop_reason } = turns[i]
    if (stop_reason !== undefined) return `${turn_id}:${attempt}`
  }
  return null
}

function ConversationFindBar({
  conversationId,
  rowId,
  goTo,
  barRef,
  asked,
  onClose,
}: Omit<ConversationFindProps, "rowId" | "active" | "shown"> & {
  rowId: number
  /** Bumped every time the bar is asked for; re-focuses an open one. */
  asked: number
  onClose: () => void
}) {
  const t = useTranslations("ConversationSearch.find")
  const [finder] = useState(
    () =>
      new ConversationFinder(
        (words) => findInShown(conversationId, rowId, words),
        goTo
      )
  )
  const state = useSyncExternalStore(finder.subscribe, finder.read, finder.read)
  const [text, setText] = useState("")
  const inputRef = useRef<HTMLInputElement | null>(null)
  const composingRef = useRef(false)
  const ime = useImeGuard()

  useEffect(() => () => finder.stop(), [finder])

  // Looked for again once a turn ended, and in another copy of the transcript:
  // the agent's own, when it came up after the history was shown.
  const loaded = useConversationRuntimeStore(
    (s) => s.byConversationId.get(conversationId)?.transcript?.loaded ?? null
  )
  const ended = useConversationRuntimeStore((s) => lastEnded(s, conversationId))
  useEffect(() => {
    finder.refresh()
  }, [finder, loaded, ended])

  // Asked for again, what is there is selected, so that typing replaces it.
  useEffect(() => {
    inputRef.current?.focus()
    inputRef.current?.select()
  }, [asked])

  // The first message, which can't be scrolled down to clear the bar, starts
  // below it.
  useLayoutEffect(() => {
    const bar = barRef.current
    const over = bar?.parentElement
    if (!bar || !over) return
    const covered = bar.offsetTop + bar.offsetHeight
    over.style.setProperty("--thread-covered", `${covered}px`)
    return () => {
      over.style.removeProperty("--thread-covered")
    }
  }, [barRef])

  const close = () => {
    barRef.current
      ?.closest("[data-tile-scroll-item]")
      ?.querySelector<HTMLElement>(
        '.codeg-composer-chrome [contenteditable="true"]'
      )
      ?.focus()
    onClose()
  }

  const { words, answer } = state
  const missing = answer?.words === words && answer.matches?.length === 0

  return (
    <div
      ref={barRef}
      role="search"
      data-conversation-find=""
      className="absolute end-3 top-2 z-20 flex h-9 max-w-[calc(100%-1.5rem)] items-center gap-0.5 rounded-lg border border-border bg-popover px-1 text-popover-foreground shadow-md"
      onMouseDown={(event) => {
        // The buttons leave the focus in the input, and with it Enter and
        // Escape.
        if (event.target !== inputRef.current) event.preventDefault()
      }}
      // The menu over the thread is not about the text in here.
      onContextMenu={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || ime.isComposing(event)) return
        event.preventDefault()
        event.stopPropagation()
        close()
      }}
    >
      <input
        ref={inputRef}
        value={text}
        onChange={(event) => {
          setText(event.target.value)
          const composing =
            composingRef.current ||
            (event.nativeEvent as Partial<InputEvent>).isComposing === true
          if (!composing) finder.look(event.target.value.trim())
        }}
        onCompositionStart={(event) => {
          composingRef.current = true
          ime.props.onCompositionStart(event)
        }}
        onCompositionEnd={(event) => {
          composingRef.current = false
          ime.props.onCompositionEnd()
          // The composed word is in the box now, whether or not this engine
          // follows up with a change event of its own.
          setText(event.currentTarget.value)
          finder.look(event.currentTarget.value.trim())
        }}
        onKeyDown={(event) => {
          if (event.key !== "Enter" || ime.isComposing(event)) return
          event.preventDefault()
          finder.step(event.shiftKey ? -1 : 1)
        }}
        spellCheck={false}
        autoComplete="off"
        placeholder={t("placeholder")}
        aria-label={t("placeholder")}
        className={cn(
          "h-7 w-44 min-w-16 rounded-md border bg-background px-2.5 text-xs text-foreground outline-none",
          missing
            ? "border-destructive/60 text-destructive"
            : "border-transparent focus:border-ring/50 focus:ring-2 focus:ring-ring/20"
        )}
      />
      <FindStatus state={state} />
      <button
        type="button"
        className={ICON_BTN}
        title={t("previous")}
        aria-label={t("previous")}
        disabled={words === ""}
        onClick={() => finder.step(-1)}
      >
        <ChevronUp className="h-4 w-4" />
      </button>
      <button
        type="button"
        className={ICON_BTN}
        title={t("next")}
        aria-label={t("next")}
        disabled={words === ""}
        onClick={() => finder.step(1)}
      >
        <ChevronDown className="h-4 w-4" />
      </button>
      <button
        type="button"
        className={ICON_BTN}
        title={t("close")}
        aria-label={t("close")}
        onClick={close}
      >
        <X className="h-4 w-4" />
      </button>
    </div>
  )
}

/** Which of the messages the thread is at, or that there is none. Dimmed while
 *  it is still about the words before. */
function FindStatus({ state: { words, answer } }: { state: FindState }) {
  const t = useTranslations("ConversationSearch.find")
  const matches = answer?.matches
  const places = matches?.[answer?.at ?? -1]?.count ?? 0
  return (
    <>
      {words !== "" && answer === null && (
        <span
          aria-hidden="true"
          className="mx-1 inline-flex shrink-0 animate-spin text-muted-foreground"
        >
          <Loader2 className="size-3" />
        </span>
      )}
      {/* Always there: a live region that comes with its text is not read. */}
      <span
        aria-live="polite"
        className={cn(
          "flex shrink-0 items-center gap-1.5 text-xs whitespace-nowrap text-muted-foreground tabular-nums",
          answer !== null && "px-1",
          answer !== null && answer.words !== words && "opacity-50"
        )}
      >
        {matches === null && <span title={t("retry")}>{t("failed")}</span>}
        {matches?.length === 0 && t("none")}
        {answer && matches && matches.length > 0 && (
          <>
            <span>
              {t("position", {
                current: answer.at + 1,
                total: matches.length,
              })}
            </span>
            {places > 1 && <span>{t("places", { count: places })}</span>}
          </>
        )}
      </span>
    </>
  )
}
