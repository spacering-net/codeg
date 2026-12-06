import type { PluginPublishedEvent } from "./host-plugin-services"

export type Json =
  | null
  | boolean
  | number
  | string
  | Json[]
  | { [key: string]: Json }

type Surface = {
  readonly id: string
  readonly locale: string
}

export interface TimelineItemContext {
  readonly type: "timelineItem"
  readonly kind: string
  readonly version: number
  readonly itemId: string
  readonly conversationId: number | null
  readonly data: Json
  readonly updatedAt?: string
  readonly locale: string
}

export type ClientContext =
  | TimelineItemContext
  | (Surface &
      (
        | { readonly type: "workspacePanel"; readonly folderId: number }
        | {
            readonly type:
              | "settingsPanel"
              | "pluginDetail"
              | "activationPanel"
              | "screen"
              | "sidebarView"
          }
        | { readonly type: "filePanel"; readonly fileName: string }
        | {
            readonly type: "clientSurface"
            readonly slot: "sessionHeader" | "composer"
            readonly folderId: number | null
            readonly conversationId: number | null
            readonly sessionKey: string
          }
      ))

export interface PluginSettingsSnapshot {
  readonly version: number
  readonly revision: string
  readonly value: { [key: string]: Json }
}

export interface PluginClientLifecycleEvent {
  readonly pluginId: string
  readonly event: string
  readonly folderId: number | null
  readonly conversationId: number | null
  readonly data: Json
}

export type PluginEvent = PluginClientLifecycleEvent | PluginPublishedEvent

export interface CodegClient {
  readonly ready: Promise<ClientContext>
  readonly context: (ClientContext & { readonly data?: Json; readonly updatedAt?: string }) | null
  onContextUpdate(
    listener: (update: {
      readonly data: Json | undefined
      readonly updatedAt: string | undefined
      readonly context: ClientContext & {
        readonly data?: Json
        readonly updatedAt?: string
      }
    }) => void
  ): () => void
  call(method: string, input?: Json): Promise<Json>
  readonly settings: {
    read(): Promise<PluginSettingsSnapshot>
    save(
      revision: string,
      value: PluginSettingsSnapshot["value"]
    ): Promise<PluginSettingsSnapshot>
  }
  readonly events: {
    subscribe(listener: (event: PluginEvent) => void): () => void
  }
  /** Available while the active composer contribution is open. */
  readonly composer?: {
    insertText(text: string): Promise<{ inserted: true; length: number }>
  }
  /** Available while the selected file panel is open for a text file. */
  readonly file?: {
    /**
     * Reads the current in-memory text snapshot of the active file tab.
     * Files exceeding 64 KiB UTF-8 are safely truncated (`truncated: true`).
     * `bufferRevision` is a monotonic revision token automatically captured by
     * the bridge for CAS write protection.
     */
    readText(): Promise<{
      text: string
      truncated: boolean
      bufferRevision: number
    }>
    /**
     * Available only to the active file panel declared with `writable: true`.
     * Replaces the open file's editor buffer through Codeg's usual save flow.
     * Rejects when the file was truncated at 64 KiB or when `expectedRevision`
     * (explicit or auto-captured from `readText()`) conflicts with a newer
     * buffer revision from user edits or external reloads.
     */
    writeText?(
      text: string,
      options?: { expectedRevision?: number }
    ): Promise<{ updated: true; length: number; bufferRevision: number }>
  }
}

declare global {
  interface Window {
    readonly codeg: CodegClient
  }
}
