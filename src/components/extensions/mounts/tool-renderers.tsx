"use client"

/**
 * Extension renderers of tool calls (plan §8.5 `toolRenderers`, phase
 * two): for a call matching a renderer (tool name or kind, running and/or
 * completed), the extension answers `keep`, `omit` or `replace` with a
 * json-render spec. Display only: the agent's result never changes. A
 * completed row is asked again when the extension's settings change.
 *
 * Owner after K2: B2 (with its wiring in `activity-timeline.tsx`).
 */

import type { ToolRenderResult } from "@/lib/extensions/types.gen"

export interface ExtensionToolCallInfo {
  conversationId: number
  toolCallId: string
  /** The tool's name, when the agent gave one. */
  name: string | null
  /** Codeg's tool kind (`read`, `edit`, `command`, …). */
  kind: string
  title: string
  status: string
  rawInput?: unknown
  output?: string | null
}

/** How the extensions want this call shown; `null` = as Codeg shows it. */
export function useExtensionToolRender(
  call: ExtensionToolCallInfo
): ToolRenderResult | null {
  void call
  // NOT_IMPLEMENTED(B2)
  return null
}
