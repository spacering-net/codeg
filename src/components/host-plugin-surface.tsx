"use client"

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { useLocale, useTranslations } from "next-intl"
import { Button } from "@/components/ui/button"
import { toErrorMessage } from "@/lib/app-error"
import {
  MAX_PLUGIN_FILE_WRITE_TEXT_BYTES,
  PLUGIN_LIFECYCLE_EVENT_CHANNEL,
  PLUGIN_PUBLISHED_EVENT_CHANNEL,
  getHostPluginIdentityInStore,
  isCatalogRevalidating,
  isCatalogSyncPending,
  isCurrentReadyHostTransport,
  matchesPluginPublishedEventScope,
  parsePluginPublishedEvent,
  subscribeCatalogInvalidated,
  subscribeHostCatalogChange,
  useHostPlugins,
  usePluginClientHtml,
  validatePluginComposerInsertPayload,
  validatePluginFileReadRequest,
  validatePluginFileReadTextResult,
  validatePluginFileWriteRequest,
  type HostPluginSessionContext,
  type PluginClientSurfaceSlot,
  type PluginComposerInsertResult,
  type PluginFileReadTextResult,
  type PluginFileWriteTextOptions,
  type PluginFileWriteTextResult,
  type PluginLifecycleEvent,
} from "@/lib/host-plugins"
import type { Transport } from "@/lib/transport"
import { cn } from "@/lib/utils"

const useIsomorphicLayoutEffect =
  typeof window !== "undefined" ? useLayoutEffect : useEffect

export type SurfaceContext =
  | ({ id: string } & (
      | { type: "workspacePanel"; folderId: number }
      | { type: "settingsPanel" }
      | { type: "pluginDetail" }
      | { type: "activationPanel" }
      | { type: "screen" }
      | { type: "sidebarView"; folderId?: number | null }
      | {
          type: "filePanel"
          /** Bare file name exposed to the plugin iframe (never a directory or absolute path). */
          fileName: string
          /** Internal host-only scope identity (e.g. tab id) used to restart the
           *  iframe when switching between different files with the same name.
           *  Never sent to the iframe. */
          fileScopeKey: string
          /** Internal host-only workspace folder id forwarded to `host_plugins_call`.
           *  Never exposed in iframe `initialContext`. */
          folderId?: number | null
        }
      | ({
          type: "clientSurface"
          slot: PluginClientSurfaceSlot
        } & HostPluginSessionContext)
    ))
  | {
      type: "timelineItem"
      kind: string
      version: number
      itemId: string
      conversationId: number | null
      folderId?: number | null
      data?: unknown
      updatedAt?: string
    }

export type PluginComposerInsertHandler = (
  text: string
) => PluginComposerInsertResult | Promise<PluginComposerInsertResult>

export type PluginFileReadTextHandler = () =>
  | PluginFileReadTextResult
  | Promise<PluginFileReadTextResult>

export type PluginFileWriteTextHandler = (
  text: string,
  options?: PluginFileWriteTextOptions
) => PluginFileWriteTextResult | Promise<PluginFileWriteTextResult>

export interface HostPluginSurfaceProps {
  pluginId: string
  title: string
  context: SurfaceContext
  /** Optional incremental payload pushed over MessagePort without remounting the iframe. */
  contextData?: unknown
  /** Optional timestamp / version marker pushed alongside `contextData`. */
  updatedAt?: string
  /** Allow the plugin bridge to request controlled height adjustments. */
  autoResize?: boolean
  minHeight?: number
  maxHeight?: number
  /** Optional callback invoked with the clamped height (px) on plugin resize. */
  onHeightChange?: (height: number) => void
  className?: string
  /** Controlled plain-text insertion handler; honored ONLY for `composer` clientSurfaces. */
  onComposerInsertText?: PluginComposerInsertHandler
  /** Read-only current text file snapshot handler; honored ONLY for `filePanel` surfaces. */
  onFileReadText?: PluginFileReadTextHandler
  /** Controlled current text file buffer write handler; honored ONLY for writable `filePanel` surfaces. */
  onFileWriteText?: PluginFileWriteTextHandler
}

const CLIENT_TIMEOUT_MS = 12_000
const MAX_PENDING_CALLS = 4
const MAX_INPUT_BYTES = 64 * 1024
// Accommodate a full 64 KiB UTF-8 text payload even with JSON string escaping
// (up to 6 chars per escaped control character plus envelope overhead) so
// exact-limit and slightly-oversized writes reach validatePluginFileWriteRequest.
const MAX_FILE_INPUT_JSON_LENGTH = 6 * MAX_PLUGIN_FILE_WRITE_TEXT_BYTES + 1024
export const DEFAULT_PLUGIN_MIN_HEIGHT = 48
export const DEFAULT_PLUGIN_MAX_HEIGHT = 480

const CLIENT_POLICY = [
  "default-src 'none'",
  "style-src 'unsafe-inline'",
  "img-src data:",
  "font-src data:",
  "script-src 'unsafe-inline'",
  "base-uri 'none'",
  "form-action 'none'",
].join("; ")

function buildInjectedHead(
  key: string,
  options: {
    composerInsert: boolean
    fileReadText: boolean
    fileWriteText: boolean
  }
): string {
  const composerSnippet = options.composerInsert
    ? `api.composer = Object.freeze({
    insertText: (text) => request("composer", { type: "insertText", text }),
  });`
    : ""
  const fileSnippet = options.fileReadText
    ? `let lastReadRevision = null;
  let lastReadTruncated = false;
  api.file = Object.freeze({
    readText: async (...args) => {
      if (args.length > 0) {
        throw new Error("file.readText does not accept arguments");
      }
      const snapshot = await request("file", { type: "readText" });
      if (snapshot && typeof snapshot === "object") {
        if (Number.isSafeInteger(snapshot.bufferRevision)) {
          lastReadRevision = snapshot.bufferRevision;
        }
        lastReadTruncated = snapshot.truncated === true;
      }
      return snapshot;
    },${
      options.fileWriteText
        ? `
    writeText: (...args) => {
      if (args.length < 1 || args.length > 2 || typeof args[0] !== "string") {
        return Promise.reject(new Error("file.writeText requires a text string and optional options"));
      }
      const options = args[1];
      if (options !== undefined && (!options || typeof options !== "object" || Array.isArray(options))) {
        return Promise.reject(new Error("file.writeText options must be an object"));
      }
      const hasExplicitRevision = Boolean(options && Object.prototype.hasOwnProperty.call(options, "expectedRevision"));
      const expectedRevision = hasExplicitRevision ? options.expectedRevision : lastReadRevision;
      if (lastReadTruncated && !hasExplicitRevision) {
        return Promise.reject(new Error("Cannot overwrite a file exceeding the 64 KiB truncation limit"));
      }
      const payload = expectedRevision !== null && expectedRevision !== undefined
        ? { type: "writeText", text: args[0], expectedRevision }
        : { type: "writeText", text: args[0] };
      return request("file", payload).then((result) => {
        if (result && typeof result === "object" && Number.isSafeInteger(result.bufferRevision)) {
          lastReadRevision = result.bufferRevision;
          lastReadTruncated = false;
        }
        return result;
      });
    },`
        : ""
    }
  });`
    : ""
  return `<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="${CLIENT_POLICY}">
<meta name="viewport" content="width=device-width, initial-scale=1">
<script>
(() => {
  const key = ${JSON.stringify(key)};
  const pending = new Map();
  const subscribers = new Set();
  const contextListeners = new Set();
  let currentContext = null;
  let seq = 0;
  let port;
  let lastHeight = 0;
  let resizeTimer = null;
  let resizeObserverStarted = false;
  const reportHeight = () => {
    if (!port || !document.body) return;
    const height = Math.ceil(Math.max(
      document.body.scrollHeight || 0,
      document.documentElement ? document.documentElement.scrollHeight || 0 : 0
    ));
    if (height > 0 && height !== lastHeight) {
      lastHeight = height;
      port.postMessage({ type: "resize", height });
    }
  };
  const scheduleHeight = () => {
    if (resizeTimer !== null) return;
    resizeTimer = setTimeout(() => {
      resizeTimer = null;
      reportHeight();
    }, 50);
  };
  const startResizeObserver = () => {
    if (resizeObserverStarted) return;
    const attach = () => {
      if (resizeObserverStarted || !document.body) return;
      resizeObserverStarted = true;
      reportHeight();
      if (typeof ResizeObserver !== "undefined") {
        const observer = new ResizeObserver(scheduleHeight);
        observer.observe(document.body);
      }
    };
    if (document.body) attach();
    else addEventListener("DOMContentLoaded", attach, { once: true });
  };
  const ready = new Promise(resolve => {
    const announce = () => parent.postMessage({ type: "codeg-plugin-ready", key }, "*");
    const interval = setInterval(announce, 150);
    const bind = event => {
      if (event.source !== parent || event.data?.type !== "codeg-plugin-port" || !event.ports[0]) return;
      removeEventListener("message", bind);
      clearInterval(interval);
      port = event.ports[0];
      port.onmessage = ({ data }) => {
        if (data.type === "context") {
          currentContext = Object.freeze(data.context);
          resolve(currentContext);
          startResizeObserver();
          return;
        }
        if (data.type === "context-update") {
          currentContext = Object.freeze(
            Object.assign({}, currentContext || {}, {
              data: data.data,
              updatedAt: data.updatedAt,
            })
          );
          for (const listener of contextListeners) {
            listener({
              data: data.data,
              updatedAt: data.updatedAt,
              context: currentContext,
            });
          }
          return;
        }
        if (data.type === "event") {
          for (const listener of subscribers) listener(data.value);
          return;
        }
        const request = pending.get(data.id);
        if (!request) return;
        pending.delete(data.id);
        data.ok ? request.resolve(data.value) : request.reject(new Error(data.error));
      };
      port.postMessage({ type: "authenticate", key });
    };
    addEventListener("message", bind);
    setTimeout(() => clearInterval(interval), ${CLIENT_TIMEOUT_MS});
    announce();
  });
  const request = async (operation, input) => {
    await ready;
    if (pending.size >= ${MAX_PENDING_CALLS}) {
      throw new Error("Invalid or busy plugin method");
    }
    return new Promise((resolve, reject) => {
      const id = ++seq;
      const timeout = setTimeout(() => {
        pending.delete(id);
        reject(new Error("Plugin method timed out"));
      }, ${CLIENT_TIMEOUT_MS});
      pending.set(id, {
        resolve: value => { clearTimeout(timeout); resolve(value); },
        reject: error => { clearTimeout(timeout); reject(error); },
      });
      try { port.postMessage({ id, operation, json: JSON.stringify(input) }); }
      catch (error) { pending.get(id).reject(error); pending.delete(id); }
    });
  };
  const call = (method, input = null) => request("call", { method, input });
  const settings = Object.freeze({
    read: () => request("settings", { type: "read" }),
    save: (revision, value) => request("settings", { type: "save", revision, value }),
  });
  const events = Object.freeze({
    subscribe(listener) {
      subscribers.add(listener);
      return () => subscribers.delete(listener);
    },
  });
  const onContextUpdate = listener => {
    contextListeners.add(listener);
    return () => contextListeners.delete(listener);
  };
  const api = { ready, call, settings, events, onContextUpdate };
  ${composerSnippet}
  ${fileSnippet}
  Object.defineProperty(api, "context", {
    enumerable: true,
    get: () => currentContext,
  });
  Object.defineProperty(window, "codeg", { value: Object.freeze(api) });
})();
</script>`
}

const LEADING_DOCTYPE_RE = /^(?:\uFEFF)?[ \t\r\n]*<!doctype\s+html\s*>/i

/**
 * Emit a host-controlled security shell (UTF-8 charset, strict CSP `<meta>`,
 * and `window.codeg` bridge `<script>`) strictly BEFORE any untrusted plugin
 * HTML bytes (P0-B).
 *
 * Strips only an optional leading UTF-8 BOM/ASCII whitespace and a single
 * literal `<!doctype html>` declaration at index 0 — never scanning past
 * comments, raw-text elements (`<textarea>`, `<title>`), or tags inside the
 * plugin HTML — so the HTML5 parser always places our CSP `<meta>` as the
 * first node of `document.head` and no comment/tag trick can neutralize it.
 */
export function buildDocument(
  html: string,
  key: string,
  options: {
    composerInsert?: boolean
    fileReadText?: boolean
    fileWriteText?: boolean
  } = {}
): string {
  const injected = buildInjectedHead(key, {
    composerInsert: Boolean(options.composerInsert),
    fileReadText: Boolean(options.fileReadText),
    fileWriteText: Boolean(options.fileWriteText),
  })
  const untrustedBody = html.replace(LEADING_DOCTYPE_RE, "")
  return `<!doctype html>${injected}\n${untrustedBody}`
}

export function HostPluginSurface({
  pluginId,
  title,
  context,
  contextData,
  updatedAt,
  autoResize = true,
  minHeight = DEFAULT_PLUGIN_MIN_HEIGHT,
  maxHeight = DEFAULT_PLUGIN_MAX_HEIGHT,
  onHeightChange,
  className,
  onComposerInsertText,
  onFileReadText,
  onFileWriteText,
}: HostPluginSurfaceProps) {
  const t = useTranslations("HostPlugins")
  const locale = useLocale()
  const {
    data: catalog,
    transport: catalogTransport,
    hostGeneration: catalogHostGeneration,
  } = useHostPlugins(true)
  const catalogActivePlugin = Array.isArray(catalog)
    ? catalog.find(
        (plugin) => plugin.manifest.id === pluginId && plugin.enabled
      )
    : undefined
  const storeIdentity = getHostPluginIdentityInStore(
    catalogTransport,
    pluginId,
    catalogHostGeneration
  )
  const activePluginIdentity = catalogActivePlugin
    ? typeof catalogActivePlugin.activationGeneration === "number" &&
      Number.isSafeInteger(catalogActivePlugin.activationGeneration)
      ? `gen:${catalogActivePlugin.activationGeneration}`
      : `${catalogActivePlugin.manifest.version}|${catalogActivePlugin.reviewFingerprint ?? ""}|${catalogActivePlugin.installedAt ?? ""}`
    : typeof storeIdentity === "string"
      ? storeIdentity
      : null
  const catalogRevalidating = isCatalogRevalidating(
    catalogTransport,
    catalogHostGeneration
  )
  const catalogSyncPending = isCatalogSyncPending(
    catalogTransport,
    catalogHostGeneration
  )
  const frameMountScope = `${catalogHostGeneration}:${pluginId}:${activePluginIdentity ?? ""}`
  const [mountedFrameScope, setMountedFrameScope] = useState<string | null>(
    null
  )
  const deferUntilCatalogSynced =
    catalogRevalidating ||
    (catalogSyncPending && mountedFrameScope !== frameMountScope)
  const htmlEnabled =
    !deferUntilCatalogSynced &&
    (!Array.isArray(catalog) || Boolean(catalogActivePlugin))
  const { data, error, refresh, transport, hostGeneration } =
    usePluginClientHtml(pluginId, htmlEnabled, activePluginIdentity)
  if (
    !deferUntilCatalogSynced &&
    data &&
    transport &&
    mountedFrameScope !== frameMountScope
  ) {
    setMountedFrameScope(frameMountScope)
  }
  // P1-2: immediately unmount the iframe (and close its MessagePort) when the
  // shared catalog reports that this plugin was disabled or uninstalled, and
  // bind both HTML cache and frame identity directly to the persisted
  // activationGeneration from first mount.
  const catalogLoadedForHost =
    Array.isArray(catalog) &&
    catalogTransport != null &&
    catalogTransport === transport
  const activePlugin = catalogLoadedForHost ? catalogActivePlugin : undefined
  const pluginRevoked =
    !deferUntilCatalogSynced && catalogLoadedForHost && !activePlugin
  if (pluginRevoked) {
    return null
  }
  if (deferUntilCatalogSynced) {
    return <p className="text-xs text-muted-foreground">{t("loading")}</p>
  }
  if (error) {
    return (
      <div className="space-y-2">
        <p role="alert" className="break-words text-xs text-destructive">
          {toErrorMessage(error)}
        </p>
        <Button size="xs" variant="outline" onClick={refresh}>
          {t("retry")}
        </Button>
      </div>
    )
  }
  if (!data || !transport) {
    return <p className="text-xs text-muted-foreground">{t("loading")}</p>
  }
  return (
    <PluginFrame
      key={activePluginIdentity ?? "pending"}
      pluginId={pluginId}
      title={title}
      html={data}
      locale={locale}
      context={context}
      contextData={contextData}
      updatedAt={updatedAt}
      autoResize={autoResize}
      minHeight={minHeight}
      maxHeight={maxHeight}
      onHeightChange={onHeightChange}
      host={transport}
      hostGeneration={hostGeneration}
      className={className}
      onComposerInsertText={onComposerInsertText}
      onFileReadText={onFileReadText}
      onFileWriteText={onFileWriteText}
    />
  )
}

function safeSerializeContextData(value: unknown): string | undefined {
  if (value === undefined) return undefined
  try {
    return JSON.stringify(value)
  } catch {
    return undefined
  }
}

function PluginFrame({
  pluginId,
  title,
  context,
  contextData,
  updatedAt,
  autoResize,
  minHeight,
  maxHeight,
  onHeightChange,
  locale,
  html,
  host,
  hostGeneration,
  className,
  onComposerInsertText,
  onFileReadText,
  onFileWriteText,
}: {
  pluginId: string
  title: string
  context: SurfaceContext
  contextData?: unknown
  updatedAt?: string
  autoResize: boolean
  minHeight: number
  maxHeight: number
  onHeightChange?: (height: number) => void
  locale: string
  html: string
  host: Transport
  hostGeneration: number
  className?: string
  onComposerInsertText?: PluginComposerInsertHandler
  onFileReadText?: PluginFileReadTextHandler
  onFileWriteText?: PluginFileWriteTextHandler
}) {
  const effectiveContextData =
    contextData !== undefined
      ? contextData
      : context.type === "timelineItem"
        ? context.data
        : undefined
  const effectiveUpdatedAt =
    updatedAt ??
    (context.type === "timelineItem" ? context.updatedAt : undefined)
  const effectiveDataJson = safeSerializeContextData(effectiveContextData)

  const frame = useRef<HTMLIFrameElement>(null)
  const portRef = useRef<MessagePort | null>(null)
  const connectedRef = useRef(false)
  const latestUpdateRef = useRef<{
    data: unknown
    dataJson?: string
    updatedAt?: string
  }>({
    data: effectiveContextData,
    dataJson: effectiveDataJson,
    updatedAt: effectiveUpdatedAt,
  })
  const lastSentUpdateRef = useRef<{
    data: unknown
    dataJson?: string
    updatedAt?: string
  }>({
    data: effectiveContextData,
    dataJson: effectiveDataJson,
    updatedAt: effectiveUpdatedAt,
  })
  const resizeConfigRef = useRef({ autoResize, minHeight, maxHeight })
  const onHeightChangeRef = useRef(onHeightChange)
  const [frameHeight, setFrameHeight] = useState<{
    handshake: string
    height: number
  } | null>(null)

  const type = context.type
  const id = context.type === "timelineItem" ? undefined : context.id
  const slot = context.type === "clientSurface" ? context.slot : undefined
  const folderId =
    context.type === "workspacePanel" || context.type === "clientSurface"
      ? context.folderId
      : undefined
  const callFolderId =
    context.type === "workspacePanel" ||
    context.type === "clientSurface" ||
    context.type === "sidebarView" ||
    context.type === "filePanel" ||
    context.type === "timelineItem"
      ? context.folderId
      : undefined
  const conversationId =
    context.type === "clientSurface" || context.type === "timelineItem"
      ? context.conversationId
      : undefined
  const sessionKey =
    context.type === "clientSurface" ? context.sessionKey : undefined
  const fileName = context.type === "filePanel" ? context.fileName : undefined
  const fileScopeKey =
    context.type === "filePanel" ? context.fileScopeKey : undefined
  const kind = context.type === "timelineItem" ? context.kind : undefined
  const version = context.type === "timelineItem" ? context.version : undefined
  const itemId = context.type === "timelineItem" ? context.itemId : undefined

  const allowComposerInsert =
    type === "clientSurface" &&
    slot === "composer" &&
    Boolean(onComposerInsertText)
  const allowFileReadText = type === "filePanel" && Boolean(onFileReadText)
  const allowFileWriteText = allowFileReadText && Boolean(onFileWriteText)
  const composerInsertRef = useRef(onComposerInsertText)
  const fileReadTextRef = useRef(onFileReadText)
  const fileWriteTextRef = useRef(onFileWriteText)
  const callFolderIdRef = useRef(callFolderId)
  useIsomorphicLayoutEffect(() => {
    composerInsertRef.current = onComposerInsertText
    fileReadTextRef.current = onFileReadText
    fileWriteTextRef.current = onFileWriteText
    onHeightChangeRef.current = onHeightChange
    callFolderIdRef.current = callFolderId
  }, [
    onComposerInsertText,
    onFileReadText,
    onFileWriteText,
    onHeightChange,
    callFolderId,
  ])

  const { handshake, doc } = useMemo(() => {
    const nextHandshake = Array.from(
      crypto.getRandomValues(new Uint8Array(16)),
      (byte) => byte.toString(16).padStart(2, "0")
    ).join("")
    return {
      handshake: nextHandshake,
      doc: buildDocument(html, nextHandshake, {
        composerInsert: allowComposerInsert,
        fileReadText: allowFileReadText,
        fileWriteText: allowFileWriteText,
      }),
    }
    // `contextData`, `context.data`, and `updatedAt` are deliberately excluded
    // so incremental data updates flow over the live MessagePort instead of
    // remounting the iframe.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    html,
    type,
    id,
    slot,
    folderId,
    conversationId,
    sessionKey,
    fileName,
    fileScopeKey,
    kind,
    version,
    itemId,
    allowComposerInsert,
    allowFileReadText,
    allowFileWriteText,
    locale,
    host,
    hostGeneration,
    pluginId,
  ])

  // Keep refs synchronized with latest props without restarting the iframe.
  useEffect(() => {
    resizeConfigRef.current = { autoResize, minHeight, maxHeight }
  }, [autoResize, minHeight, maxHeight])

  useEffect(() => {
    latestUpdateRef.current = {
      data: effectiveContextData,
      dataJson: effectiveDataJson,
      updatedAt: effectiveUpdatedAt,
    }
    if (!connectedRef.current || !portRef.current) return
    const sameData =
      lastSentUpdateRef.current.data === effectiveContextData ||
      (effectiveDataJson !== undefined &&
        lastSentUpdateRef.current.dataJson === effectiveDataJson)
    if (
      sameData &&
      lastSentUpdateRef.current.updatedAt === effectiveUpdatedAt
    ) {
      return
    }
    lastSentUpdateRef.current = {
      data: effectiveContextData,
      dataJson: effectiveDataJson,
      updatedAt: effectiveUpdatedAt,
    }
    portRef.current.postMessage({
      type: "context-update",
      data: effectiveContextData,
      updatedAt: effectiveUpdatedAt,
    })
  }, [effectiveContextData, effectiveDataJson, effectiveUpdatedAt])

  useEffect(() => {
    let channel: MessageChannel | undefined
    let unsubscribeLifecycle: (() => void) | undefined
    let unsubscribePublished: (() => void) | undefined
    let closed = false
    let catalogPending = isCatalogSyncPending(host, hostGeneration)
    let baselineIdentity = getHostPluginIdentityInStore(
      host,
      pluginId,
      hostGeneration
    )

    const disconnectPort = () => {
      closed = true
      connectedRef.current = false
      portRef.current = null
      if (channel) {
        channel.port1.onmessage = null
        channel.port1.close()
      }
    }

    const isPluginRevokedOrSuspended = () => {
      if (catalogPending || isCatalogSyncPending(host, hostGeneration)) {
        return true
      }
      const currentIdentity = getHostPluginIdentityInStore(
        host,
        pluginId,
        hostGeneration
      )
      if (currentIdentity === false) {
        disconnectPort()
        return true
      }
      if (typeof currentIdentity === "string") {
        if (
          typeof baselineIdentity === "string" &&
          currentIdentity !== baselineIdentity
        ) {
          disconnectPort()
          return true
        }
        if (baselineIdentity === null) {
          baselineIdentity = currentIdentity
        }
      }
      return false
    }

    const isPluginActive = () =>
      !closed &&
      isCurrentReadyHostTransport(host) &&
      !isPluginRevokedOrSuspended()

    // P1-2: Synchronously suspend the port the instant CATALOG_CHANGED fires
    // (before async `host_plugins_list` resolves), and permanently close the
    // port if the refreshed catalog disables, removes, or replaces the plugin
    // (version / reviewFingerprint / installedAt change).
    const unsubscribeCatalogInvalidated = subscribeCatalogInvalidated(
      host,
      hostGeneration,
      () => {
        if (closed) return
        catalogPending = true
      }
    )
    const unsubscribeCatalogChange = subscribeHostCatalogChange(
      host,
      hostGeneration,
      () => {
        if (closed) return
        const currentIdentity = getHostPluginIdentityInStore(
          host,
          pluginId,
          hostGeneration
        )
        if (currentIdentity === false) {
          disconnectPort()
          return
        }
        if (typeof currentIdentity === "string") {
          if (
            typeof baselineIdentity === "string" &&
            currentIdentity !== baselineIdentity
          ) {
            disconnectPort()
            return
          }
          baselineIdentity = currentIdentity
        }
        if (!isCatalogSyncPending(host, hostGeneration)) {
          catalogPending = false
        }
      }
    )

    function connect(event: MessageEvent) {
      if (
        closed ||
        channel ||
        event.origin !== "null" ||
        event.source !== frame.current?.contentWindow ||
        event.data?.type !== "codeg-plugin-ready" ||
        event.data?.key !== handshake
      ) {
        return
      }
      channel = new MessageChannel()
      const { port1, port2 } = channel
      let activeCalls = 0
      let connected = false
      let portLastReadRevision: number | null = null

      port1.onmessage = async ({ data }) => {
        if (closed) return
        if (!connected) {
          if (data?.type !== "authenticate" || data.key !== handshake) return
          connected = true
          connectedRef.current = true
          portRef.current = port1

          const {
            data: initialData,
            dataJson: initialDataJson,
            updatedAt: initialUpdatedAt,
          } = latestUpdateRef.current
          lastSentUpdateRef.current = {
            data: initialData,
            dataJson: initialDataJson,
            updatedAt: initialUpdatedAt,
          }
          const initialContext =
            type === "timelineItem"
              ? {
                  type: "timelineItem" as const,
                  kind,
                  version,
                  itemId,
                  conversationId: conversationId ?? null,
                  data: initialData !== undefined ? initialData : null,
                  ...(initialUpdatedAt !== undefined
                    ? { updatedAt: initialUpdatedAt }
                    : {}),
                  locale,
                }
              : (() => {
                  const baseContext =
                    type === "clientSurface"
                      ? {
                          type,
                          slot,
                          id,
                          folderId: folderId ?? null,
                          conversationId: conversationId ?? null,
                          sessionKey,
                          locale,
                        }
                      : type === "filePanel"
                        ? {
                            type,
                            id,
                            fileName,
                            locale,
                          }
                        : { type, id, folderId, locale }
                  return initialData !== undefined ||
                    initialUpdatedAt !== undefined
                    ? {
                        ...baseContext,
                        ...(initialData !== undefined
                          ? { data: initialData }
                          : {}),
                        ...(initialUpdatedAt !== undefined
                          ? { updatedAt: initialUpdatedAt }
                          : {}),
                      }
                    : baseContext
                })()

          port1.postMessage({
            type: "context",
            context: initialContext,
          })

          if (typeof host.subscribe === "function") {
            void host
              .subscribe<PluginLifecycleEvent>(
                PLUGIN_LIFECYCLE_EVENT_CHANNEL,
                (pluginEvent) => {
                  if (closed || pluginEvent.pluginId !== pluginId) return
                  if (type === "workspacePanel") {
                    if (pluginEvent.folderId !== folderId) return
                  } else if (type === "clientSurface") {
                    if (folderId != null) {
                      if (pluginEvent.folderId !== folderId) return
                    } else if (pluginEvent.folderId != null) {
                      return
                    }
                    if (
                      pluginEvent.conversationId != null &&
                      pluginEvent.conversationId !== conversationId
                    ) {
                      return
                    }
                  } else if (type === "timelineItem") {
                    if (
                      pluginEvent.conversationId != null &&
                      pluginEvent.conversationId !== conversationId
                    ) {
                      return
                    }
                  }
                  port1.postMessage({ type: "event", value: pluginEvent })
                }
              )
              .then(
                (stop) => {
                  if (closed) stop()
                  else unsubscribeLifecycle = stop
                },
                () => undefined
              )
            void host
              .subscribe<unknown>(PLUGIN_PUBLISHED_EVENT_CHANNEL, (raw) => {
                if (closed) return
                const parsed = parsePluginPublishedEvent(raw)
                if (!parsed) return
                if (
                  !matchesPluginPublishedEventScope(parsed, {
                    pluginId,
                    folderId,
                    conversationId,
                  })
                ) {
                  return
                }
                port1.postMessage({ type: "event", value: parsed })
              })
              .then(
                (stop) => {
                  if (closed) stop()
                  else unsubscribePublished = stop
                },
                () => undefined
              )
          }
          return
        }

        if (data?.type === "resize") {
          const cfg = resizeConfigRef.current
          if (
            cfg.autoResize &&
            typeof data.height === "number" &&
            Number.isFinite(data.height)
          ) {
            const clamped = Math.min(
              cfg.maxHeight,
              Math.max(cfg.minHeight, Math.round(data.height))
            )
            setFrameHeight({ handshake, height: clamped })
            onHeightChangeRef.current?.(clamped)
          }
          return
        }

        if (
          !Number.isSafeInteger(data?.id) ||
          (data.operation !== "call" &&
            data.operation !== "settings" &&
            data.operation !== "composer" &&
            data.operation !== "file") ||
          typeof data.json !== "string"
        ) {
          return
        }
        const requestId = data.id
        const maxJsonLength =
          data.operation === "file"
            ? MAX_FILE_INPUT_JSON_LENGTH
            : MAX_INPUT_BYTES
        if (
          activeCalls >= MAX_PENDING_CALLS ||
          data.json.length > maxJsonLength
        ) {
          port1.postMessage({
            id: requestId,
            ok: false,
            error: "Invalid or busy plugin method",
          })
          return
        }
        activeCalls += 1
        try {
          if (isPluginRevokedOrSuspended()) {
            throw new Error("Plugin is no longer enabled")
          }
          if (!isPluginActive()) {
            throw new Error(
              data.operation === "composer"
                ? "Plugin composer surface is no longer active"
                : "Plugin is no longer enabled"
            )
          }
          const input: unknown = JSON.parse(data.json)
          let value: unknown
          if (data.operation === "composer") {
            const insertHandler = allowComposerInsert
              ? composerInsertRef.current
              : undefined
            if (!insertHandler || !isPluginActive()) {
              throw new Error("Composer insertion is unavailable")
            }
            const text = validatePluginComposerInsertPayload(input)
            value = await insertHandler(text)
            if (!isPluginActive()) {
              throw new Error("Composer insertion is unavailable")
            }
          } else if (data.operation === "file") {
            const opType =
              input &&
              typeof input === "object" &&
              !Array.isArray(input) &&
              "type" in input
                ? (input as { type: unknown }).type
                : undefined
            if (opType === "writeText") {
              const writeTextHandler = allowFileWriteText
                ? fileWriteTextRef.current
                : undefined
              if (!writeTextHandler || !isPluginActive()) {
                throw new Error("File write is unavailable")
              }
              const parsed = validatePluginFileWriteRequest(input)
              const expectedRevision =
                parsed.expectedRevision ?? portLastReadRevision ?? undefined
              const result = await writeTextHandler(parsed.text, {
                ...(expectedRevision !== undefined ? { expectedRevision } : {}),
              })
              if (!isPluginActive()) {
                throw new Error("File editor is no longer active")
              }
              if (Number.isSafeInteger(result.bufferRevision)) {
                portLastReadRevision = result.bufferRevision
              }
              value = result
            } else {
              const readTextHandler = allowFileReadText
                ? fileReadTextRef.current
                : undefined
              if (!readTextHandler || !isPluginActive()) {
                throw new Error("File snapshot is unavailable")
              }
              validatePluginFileReadRequest(input)
              const snapshot = await readTextHandler()
              if (!isPluginActive()) {
                throw new Error("File snapshot is no longer active")
              }
              const validated = validatePluginFileReadTextResult(
                snapshot?.text,
                snapshot?.bufferRevision
              )
              const result: PluginFileReadTextResult = {
                ...validated,
                truncated: validated.truncated || snapshot?.truncated === true,
              }
              portLastReadRevision = result.bufferRevision
              value = result
            }
          } else {
            value = await handleRequest(
              host,
              pluginId,
              data.operation,
              input,
              conversationId,
              callFolderIdRef.current
            )
            if (!isPluginActive()) {
              throw new Error("Plugin is no longer enabled")
            }
          }
          if (!closed) {
            port1.postMessage({ id: requestId, ok: true, value })
          }
        } catch (cause) {
          if (!closed) {
            port1.postMessage({
              id: requestId,
              ok: false,
              error: toErrorMessage(cause),
            })
          }
        } finally {
          activeCalls -= 1
        }
      }

      frame.current?.contentWindow?.postMessage(
        { type: "codeg-plugin-port" },
        "*",
        [port2]
      )
    }

    window.addEventListener("message", connect)
    return () => {
      disconnectPort()
      unsubscribeLifecycle?.()
      unsubscribePublished?.()
      unsubscribeCatalogInvalidated?.()
      unsubscribeCatalogChange?.()
      window.removeEventListener("message", connect)
    }
  }, [
    handshake,
    slot,
    folderId,
    conversationId,
    sessionKey,
    fileName,
    fileScopeKey,
    kind,
    version,
    itemId,
    allowComposerInsert,
    allowFileReadText,
    allowFileWriteText,
    host,
    hostGeneration,
    id,
    locale,
    pluginId,
    type,
  ])

  const appliedHeight =
    autoResize && frameHeight?.handshake === handshake
      ? frameHeight.height
      : null

  return (
    <iframe
      key={handshake}
      ref={frame}
      title={title}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      srcDoc={doc}
      style={
        appliedHeight !== null ? { height: `${appliedHeight}px` } : undefined
      }
      className={cn(
        "block h-80 w-full rounded-md border",
        autoResize && "transition-[height] duration-150",
        className
      )}
    />
  )
}

function handleRequest(
  host: Transport,
  pluginId: string,
  operation: "call" | "settings",
  payload: unknown,
  conversationId?: number | null,
  folderId?: number | null
) {
  if (operation === "settings") {
    return host.call<unknown>("host_plugins_settings", {
      pluginId,
      request: payload,
    })
  }
  if (
    !payload ||
    typeof payload !== "object" ||
    !("method" in payload) ||
    typeof payload.method !== "string" ||
    payload.method.length > 80 ||
    !("input" in payload)
  ) {
    throw new Error("Invalid plugin method")
  }
  const args: Record<string, unknown> = {
    pluginId,
    method: payload.method,
    input: payload.input,
  }
  if (conversationId != null) {
    args.conversationId = conversationId
  }
  if (folderId != null) {
    args.folderId = folderId
  }
  return host.call<unknown>("host_plugins_call", args)
}
