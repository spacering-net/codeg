import type { Json } from "./host-plugin-client"
import type { TimelineAppend } from "./host-plugin-timeline"

type Translations = Record<string, string>
type JsonSchema = boolean | { [key: string]: Json }

export interface PluginServiceContract {
  name: string
  version: number
  methods: string[]
  description?: string
  descriptionTranslations?: Translations
}

export interface PluginServiceDependency {
  service: string
  /** Defaults to 1. */
  minVersion?: number
  /** A strong dependency requires an enabled provider at activation time. */
  optional?: boolean
  /**
   * Optional pinned provider plugin ID (P1-5). When set, only this exact
   * enabled plugin ID may satisfy the dependency, preventing impersonation
   * by another plugin declaring the same service name.
   */
  providerPluginId?: string
}

export interface PluginServicesManifest {
  provides?: PluginServiceContract[]
  requires?: PluginServiceDependency[]
}

export type PluginEventScope = "host" | "workspace" | "session"

export interface PluginEventContract {
  name: string
  /** Defaults to host. */
  scope?: PluginEventScope
  payloadSchema?: JsonSchema
  description?: string
  descriptionTranslations?: Translations
}

export interface PluginEventsManifest {
  publishes?: PluginEventContract[]
}

export type PluginEventTarget =
  | { folderId?: never; conversationId?: never }
  | { folderId: number; conversationId?: never }
  | { folderId?: number; conversationId: number }

/**
 * Unified frozen fourth argument `ctx` passed to `handle(method, input, settings, ctx)`
 * for API version 2 plugins (P0-3). A single invocation may combine
 * `ctx.services.call`, `ctx.events.emit`, and `ctx.timeline.append` whenever
 * the corresponding manifest declarations and conversation scope are active.
 */
export interface PluginMethodRuntimeContext {
  readonly conversationId: number | null
  readonly services?: {
    /** Synchronously calls an enabled provider for a declared dependency. */
    call(serviceName: string, method: string, input: Json): Json
  }
  readonly events?: {
    /** Stages a declared event for publication after the call succeeds. */
    emit(name: string, payload: Json, target?: PluginEventTarget): void
  }
  readonly timeline?: {
    /** Queues a timeline item for the bound saved conversation. */
    append(item: TimelineAppend): void
  }
}

type ScopeFields =
  | { scope: "host"; folderId: null; conversationId: null }
  | { scope: "workspace"; folderId: number; conversationId: null }
  | { scope: "session"; folderId: number | null; conversationId: number }

export type PluginPublishedEvent<Payload extends Json = Json> = Readonly<
  {
    pluginId: string
    event: string
    payload: Payload
    /** UTC RFC 3339 timestamp assigned by the host. */
    emittedAt: string
  } & ScopeFields
>
