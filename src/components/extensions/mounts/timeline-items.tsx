"use client"

/**
 * Extension items in a conversation's timeline (plan §8.5 `timelineItems`,
 * phase two): the items extensions appended
 * (`conversations/appendTimelineItem`), read with `listTimelineItems` and
 * refreshed on `extensions://timeline-changed`, each drawn by its kind's
 * renderer (a json-render spec with the item's data as state, or a frame
 * panel).
 *
 * Owner after K2: B2 (with its wiring in `message-list-view.tsx`).
 *
 * The items sit in one block after the conversation's turns, oldest first
 * (`createdAt`); they are not interleaved with the turns. An item whose
 * extension is not enabled now, or whose kind its current version no longer
 * declares, is a placeholder line: the item stays stored and comes back with
 * the extension.
 *
 * A spec item is drawn display-only: its view is not one of the extension's
 * panels, so a `codeg.request` in it goes to the extension under the
 * `ext:<instance>:<kind>` key, which the extension answers only if it
 * handles requests for that name (best effort; a failure shows as the
 * panel's usual toast). The other host actions work as in any panel.
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useTranslations } from "next-intl"

import { ExtensionPanel } from "@/components/extensions/declarative-panel"
import {
  MountFrameCallsProvider,
  type MountFrameCallHandler,
} from "@/components/extensions/mounts/frame-calls"
import { useExtensionPanelContext } from "@/components/extensions/panel-context"
import { ExtensionPanelHost } from "@/components/extensions/panel-host"
import {
  useEnabledExtensions,
  useExtensionName,
} from "@/components/extensions/use-extension-ui"
import { listTimelineItems, onTimelineChanged } from "@/lib/extensions/api"
import { EXT_ERROR_CODES } from "@/lib/extensions/errors"
import { formatPanelKey } from "@/lib/extensions/ids"
import { useExtensionText } from "@/lib/extensions/text"
import type {
  ExtensionContributions,
  InstanceId,
  LocalizedText,
  MountDeclarations,
  PanelContext,
  PanelSpec,
  PanelView,
  TimelineItem,
  TimelineItemContribution,
} from "@/lib/extensions/types.gen"
import { onTransportReconnect } from "@/lib/platform"
import { useExtensionsStore } from "@/stores/extensions-store"

export interface ExtensionTimelineItemsProps {
  /** The conversation. */
  conversationId: number
}

const NO_ITEMS: readonly TimelineItem[] = []

/** How long after a timeline-changed event the items are read again: a
 *  burst of events (an extension appending several) is one read. */
const REREAD_DELAY_MS = 150

const ExtensionSurfaceVisibleContext = createContext(true)

/**
 * Whether the transcript below is on screen (its tab active, its route
 * shown, the window visible). An extension's display-only spec (a timeline
 * item, a tool call's replacement) runs its actions only while it is: a
 * hidden transcript stays mounted, and a `watch` firing there must not act
 * on whatever is on screen instead. Without a provider: on screen.
 */
export function ExtensionSurfaceVisibleProvider({
  visible,
  children,
}: {
  visible: boolean
  children: ReactNode
}) {
  return (
    <ExtensionSurfaceVisibleContext.Provider value={visible}>
      {children}
    </ExtensionSurfaceVisibleContext.Provider>
  )
}

/** See {@link ExtensionSurfaceVisibleProvider}. */
export function useExtensionSurfaceVisible(): boolean {
  return useContext(ExtensionSurfaceVisibleContext)
}

/**
 * The placement a display-only spec is drawn with. The declarative renderer
 * runs actions for a `page` panel always and for a `workspace` one only
 * while an aux tab of its key is the active one (never, for these), so the
 * placement carries the transcript's visibility.
 */
export function displayPlacement(visible: boolean): "page" | "workspace" {
  return visible ? "page" : "workspace"
}

/**
 * An extension's phase-two mount declarations from the snapshot. The
 * generated `ExtensionContributions` gains `mounts` once the schemas are
 * exported again (CP2.0); until then it is read through this one cast.
 */
export function mountsOf(
  extension: ExtensionContributions
): MountDeclarations | null {
  return (
    (
      extension as ExtensionContributions & {
        mounts?: MountDeclarations | null
      }
    ).mounts ?? null
  )
}

/**
 * Whether conversations show (and read) extension timeline items: the
 * switch is on and an enabled extension declares a timeline item kind. A
 * boolean read from the declarations, so nothing re-renders as extensions
 * push. Items an extension that is off now left are not read meanwhile.
 */
export function useExtensionTimelineItemsShown(): boolean {
  return useExtensionsStore((state) => {
    if (!state.enabled) return false
    for (const extension of state.extensions.values()) {
      if ((mountsOf(extension)?.timelineItems?.length ?? 0) > 0) return true
    }
    return false
  })
}

/**
 * A display-only view of a json-render spec an extension gave for something
 * that is not one of its panels (a timeline item, a tool call's
 * replacement), for `<ExtensionPanel>`: the key `ext:<instance>:<id>`, a
 * minimal declarative panel titled `title`, `state` as its state (the spec's
 * own initial state when `null`). Build it once per spec and state (memo):
 * the panel reloads its store when the view's spec or state changes.
 *
 * An `id` with a `:` (`timeline:<kind>`, `toolRender:<call>`) has a key
 * that is never a real panel's (no contribution id has a `:`), so no aux
 * tab of the extension ever counts as this view being on screen.
 */
export function displayPanelView(args: {
  instance: InstanceId
  id: string
  title: LocalizedText
  spec: PanelSpec
  state: Record<string, unknown> | null
}): PanelView {
  return {
    key: formatPanelKey(args.instance, args.id),
    panel: {
      id: args.id,
      title: args.title,
      placements: [],
      ui: "declarative",
    },
    spec: args.spec,
    state: args.state,
  }
}

/** An item's data as a panel state: an object as it is, anything else
 *  under `value`. */
function stateOf(data: unknown): Record<string, unknown> {
  return typeof data === "object" && data !== null && !Array.isArray(data)
    ? (data as Record<string, unknown>)
    : { value: data }
}

/** Oldest first; items created in the same millisecond keep the backend's
 *  order (row id). */
function byCreation(items: readonly TimelineItem[]): TimelineItem[] {
  return [...items].sort((a, b) => a.createdAt - b.createdAt)
}

function itemKey(item: TimelineItem): string {
  return `${item.instance}\u0000${item.kind}\u0000${item.id}`
}

/**
 * The frame calls a timeline item's frame panel makes
 * (`MountFrameCallsProvider`): `timelineItem/read` answers the item as it
 * is now (`getItem`); any other method rejects with `method_not_found`.
 */
export function timelineItemFrameCalls(
  getItem: () => TimelineItem
): MountFrameCallHandler {
  return (method) =>
    method === "timelineItem/read"
      ? Promise.resolve(getItem())
      : Promise.reject({
          code: EXT_ERROR_CODES.methodNotFound,
          message: `a timeline item does not answer ${method}`,
        })
}

/**
 * The conversation's items, read while `enabled`: subscribed first, then
 * read; read again on a reconnect, and {@link REREAD_DELAY_MS} after a
 * timeline-changed event for this conversation (the events meanwhile join
 * that read). A late answer of an earlier read is dropped.
 */
function useTimelineItems(
  conversationId: number,
  enabled: boolean
): readonly TimelineItem[] {
  const [loaded, setLoaded] = useState<{
    conversationId: number
    items: readonly TimelineItem[]
  } | null>(null)

  useEffect(() => {
    if (!enabled || conversationId <= 0) return
    const target = String(conversationId)
    let disposed = false
    let request = 0
    let unlisten: (() => void) | undefined
    let reread: ReturnType<typeof setTimeout> | null = null

    const read = () => {
      const sent = ++request
      listTimelineItems(target)
        .then((items) => {
          if (disposed || sent !== request) return
          setLoaded({ conversationId, items: byCreation(items) })
        })
        .catch((error: unknown) => {
          if (disposed || sent !== request) return
          console.warn("[Extensions] timeline items could not be read:", error)
        })
    }

    void (async () => {
      try {
        const dispose = await onTimelineChanged((payload) => {
          if (payload.conversationId !== target || reread !== null) return
          reread = setTimeout(() => {
            reread = null
            read()
          }, REREAD_DELAY_MS)
        })
        if (disposed) {
          dispose()
          return
        }
        unlisten = dispose
      } catch (error) {
        console.error("[Extensions] timeline subscribe failed:", error)
      }
      if (!disposed) read()
    })()
    const offReconnect = onTransportReconnect(read)
    return () => {
      disposed = true
      if (reread !== null) clearTimeout(reread)
      unlisten?.()
      offReconnect?.()
    }
  }, [enabled, conversationId])

  return enabled && loaded?.conversationId === conversationId
    ? loaded.items
    : NO_ITEMS
}

/** The share of the transcript's scrollport the block may take: the thread
 *  follows its end, and the newest turn above the block stays in sight. */
const BLOCK_SHARE = 0.4

/** `BLOCK_SHARE` of the height of the transcript's scrollport around
 *  `element` (the virtualized thread's `.chat-scroll-port`), kept up to date;
 *  `null` until measured or where there is none (the class's 40vh then). */
function useScrollPortShare(element: HTMLElement | null): number | null {
  const [height, setHeight] = useState<number | null>(null)
  useEffect(() => {
    const port = element?.closest<HTMLElement>(".chat-scroll-port") ?? null
    if (!port || typeof ResizeObserver === "undefined") return
    // Called once as observing starts, then on every resize.
    const observer = new ResizeObserver(() => {
      setHeight(Math.max(0, Math.round(port.clientHeight * BLOCK_SHARE)))
    })
    observer.observe(port)
    return () => observer.disconnect()
  }, [element])
  return height
}

/** How close to its end, in CSS pixels, the block still counts as being at
 *  its end. */
const FOLLOW_SLACK = 8

/**
 * Keeps the block scrolled to its end while it is there: when its content
 * grows (a new item, an item that loaded taller) or the block itself
 * resizes, the newest item stays in sight. It starts at its end; scrolled
 * up by the user it stays put, until scrolled back down to its end.
 */
function useFollowBlockEnd(
  block: HTMLElement | null,
  content: HTMLElement | null
): void {
  useEffect(() => {
    if (!block || !content) return
    return followBlockEnd(block, content)
  }, [block, content])
}

/** `useFollowBlockEnd`'s effect: starts following, returns the cleanup. */
function followBlockEnd(block: HTMLElement, content: HTMLElement): () => void {
  let following = true
  const toEnd = () => {
    if (following) block.scrollTop = block.scrollHeight
  }
  const onScroll = () => {
    following =
      block.scrollHeight - block.scrollTop - block.clientHeight <= FOLLOW_SLACK
  }
  block.addEventListener("scroll", onScroll, { passive: true })
  toEnd()
  const observer =
    typeof ResizeObserver === "undefined" ? null : new ResizeObserver(toEnd)
  observer?.observe(content)
  observer?.observe(block)
  return () => {
    block.removeEventListener("scroll", onScroll)
    observer?.disconnect()
  }
}

/** A conversation's extension timeline items. */
export function ExtensionTimelineItems({
  conversationId,
}: ExtensionTimelineItemsProps) {
  const enabled = useExtensionTimelineItemsShown()
  const items = useTimelineItems(conversationId, enabled)
  const t = useTranslations("extensions.B2")
  const [block, setBlock] = useState<HTMLDivElement | null>(null)
  const [content, setContent] = useState<HTMLDivElement | null>(null)
  const maxHeight = useScrollPortShare(block)
  useFollowBlockEnd(block, content)
  if (!enabled || conversationId <= 0 || items.length === 0) return null
  return (
    <div
      ref={setBlock}
      data-ext-timeline=""
      // Scrolls on its own past its share of the transcript, following its
      // end (`useFollowBlockEnd`); its items keep their height (`shrink-0`)
      // and scroll within it.
      style={maxHeight !== null ? { maxHeight } : undefined}
      className="max-h-[40vh] min-w-0 overflow-y-auto px-1 pt-4"
    >
      <div
        ref={setContent}
        role="list"
        aria-label={t("timeline.label")}
        className="flex min-w-0 flex-col gap-4"
      >
        {items.map((item) => (
          <TimelineItemView
            key={itemKey(item)}
            item={item}
            conversationId={conversationId}
          />
        ))}
      </div>
    </div>
  )
}

function TimelineItemView({
  item,
  conversationId,
}: {
  item: TimelineItem
  conversationId: number
}) {
  const extensions = useEnabledExtensions()
  const extension = extensions?.get(item.instance) ?? null
  const declaration: TimelineItemContribution | null = extension
    ? (mountsOf(extension)?.timelineItems?.find(
        (candidate) => candidate.id === item.kind
      ) ?? null)
    : null
  const name = useExtensionName()

  if (!extension) {
    return <ItemNote item={item} name={item.instance} reason="unavailable" />
  }
  if (!declaration) {
    return <ItemNote item={item} name={name(extension)} reason="unsupported" />
  }
  return (
    <ItemCard
      item={item}
      extension={extension}
      declaration={declaration}
      conversationId={conversationId}
    />
  )
}

function ItemCard({
  item,
  extension,
  declaration,
  conversationId,
}: {
  item: TimelineItem
  extension: ExtensionContributions
  declaration: TimelineItemContribution
  conversationId: number
}) {
  const name = useExtensionName()
  const text = useExtensionText()
  const windowContext = useExtensionPanelContext()
  const visible = useExtensionSurfaceVisible()
  // No context until the window's place is known (`useExtensionPanelContext`).
  const known = windowContext !== null
  const folderId = windowContext?.folderId ?? null
  const context = useMemo<PanelContext | null>(
    () => (known ? { folderId, conversationId: String(conversationId) } : null),
    [known, folderId, conversationId]
  )
  const spec = declaration.spec
    ? (mountsOf(extension)?.timelineSpecs?.[declaration.id] ?? null)
    : null
  // Its own memo: a switch of the view's key (visibility) must not hand the
  // panel a new state object, which it would take as new item data.
  const state = useMemo(() => stateOf(item.data), [item.data])
  const view = useMemo(
    () =>
      spec
        ? displayPanelView({
            instance: item.instance,
            // On screen, the kind: `codeg.request` reaches the extension's
            // handler for that name (best effort, as the panel key
            // `ext:<instance>:<kind>`). Off screen, a key no aux tab has.
            id: visible ? item.kind : `timeline:${item.kind}`,
            title: declaration.title,
            spec,
            state,
          })
        : null,
    [spec, item.instance, item.kind, state, declaration.title, visible]
  )
  // The frame reads the item as it is when it asks.
  const itemRef = useRef(item)
  useEffect(() => {
    itemRef.current = item
  }, [item])
  const frameCalls = useCallback<MountFrameCallHandler>(
    (method, params) =>
      timelineItemFrameCalls(() => itemRef.current)(method, params),
    []
  )

  let body: ReactNode
  if (declaration.panel) {
    body = (
      // As tall as the frame asks (`autoResize`), up to 20rem; taller
      // content scrolls inside the card.
      <div className="max-h-80 min-h-0 overflow-auto">
        <MountFrameCallsProvider handler={frameCalls}>
          <ExtensionPanelHost
            panelKey={formatPanelKey(item.instance, declaration.panel)}
            placement="workspace"
            context={context}
          />
        </MountFrameCallsProvider>
      </div>
    )
  } else if (view) {
    body = (
      <ExtensionPanel
        view={view}
        extension={extension}
        placement={displayPlacement(visible)}
        context={context}
        className="h-auto overflow-visible"
      />
    )
  } else {
    return <ItemNote item={item} name={name(extension)} reason="unsupported" />
  }

  return (
    <section
      role="listitem"
      data-ext-timeline-item={item.kind}
      data-item-id={item.id}
      data-instance={item.instance}
      className="min-w-0 shrink-0 overflow-hidden rounded-lg border border-border bg-card"
    >
      <header className="flex min-w-0 items-center gap-1.5 border-b border-border px-3 py-1.5 text-xs">
        <span className="truncate font-medium">
          {text(declaration.title) || item.kind}
        </span>
        <span className="shrink-0 truncate text-muted-foreground">
          {name(extension)}
        </span>
      </header>
      {body}
    </section>
  )
}

/** One muted line standing for an item that cannot be drawn now. */
function ItemNote({
  item,
  name,
  reason,
}: {
  item: TimelineItem
  name: string
  reason: "unavailable" | "unsupported"
}) {
  const t = useTranslations("extensions.B2")
  return (
    <p
      role="listitem"
      data-ext-timeline-item={item.kind}
      data-item-id={item.id}
      data-ext-timeline-placeholder={reason}
      className="shrink-0 px-3 text-xs text-muted-foreground"
    >
      {reason === "unavailable"
        ? t("timeline.unavailable", { name })
        : t("timeline.unsupported", { name })}
    </p>
  )
}
