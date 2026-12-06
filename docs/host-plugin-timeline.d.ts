import type { Json } from "./host-plugin-client"

export type { TimelineItemContext } from "./host-plugin-client"

export interface TimelineRenderer {
  kind: string
  version: number
  title: string
  titleTranslations?: Record<string, string>
  dataSchema?: boolean | { [key: string]: Json }
}

export interface TimelineAppend {
  id: string
  kind: string
  version: number
  data: Json
}

/**
 * Frozen fourth argument `ctx` passed to `handle(method, input, settings, ctx)`
 * when a plugin method runs in the context of a saved conversation.
 */
export interface TimelineMethodContext {
  readonly conversationId: number | null
  readonly timeline?: {
    append(item: TimelineAppend): void
  }
}

export interface TimelineItem extends TimelineAppend {
  pluginId: string
  conversationId: number
  updatedAt: string
}

export interface PluginTimelineChangedEvent {
  conversationId: number
  upserted?: TimelineItem[]
  removedIds?: string[]
  fullReload?: boolean
}

export type TimelineEvent =
  | PluginTimelineChangedEvent
  | { conversationId: number; pluginId: string; item: TimelineItem }
  | { conversationId: null; pluginId: string; item: null }
  | number

export type TimelineSourceType = "tool_call" | "assistant_message"
export type TimelineTransformPhase = "streaming" | "complete"

type RendererTarget = {
  id: string
  rendererKind: string
  rendererVersion: number
  method: string
}

export type TimelineTransformer = RendererTarget &
  (
    | {
        itemType: "tool_call"
        toolNames?: string[]
        toolNamePrefixes?: string[]
      }
    | {
        itemType: "assistant_message"
        toolNames?: never
        toolNamePrefixes?: never
      }
  )

export interface TimelineSourceItem {
  id: string
  toolName?: string
  status?: string
  rawInput?: Json
  rawOutput?: Json
  text?: string
}

export interface TimelineTransformInput {
  transformerId: string
  itemType: TimelineSourceType
  phase: TimelineTransformPhase
  conversationId: number | null
  locale: string
  item: TimelineSourceItem
}

export type TimelineTransformRequest = Omit<
  TimelineTransformInput,
  "conversationId" | "locale"
> & {
  pluginId: string
  conversationId?: number | null
  locale?: string
}

export interface TimelineReplacement {
  id?: string
  kind: string
  version: number
  data: Json
}

export type TimelineTransformResult =
  | { action: "keep" }
  | { action: "omit" }
  | { action: "replace"; items: TimelineReplacement[] }

/** The host normalizes null and undefined to { action: "keep" }. */
export type TimelineTransformMethodResult =
  | TimelineTransformResult
  | null
  | undefined
