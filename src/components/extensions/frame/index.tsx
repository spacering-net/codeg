"use client"

/**
 * An iframe panel (`ui: "frame"`, plan §8.4 P7a).
 *
 * - The panel's document comes from `extensions_frame_open` through the
 *   window's transport (local desktop, Web bearer and remote desktop alike)
 *   and is shown with `srcdoc` in a sandboxed iframe (`allow-scripts
 *   allow-forms`, never `allow-same-origin`, `allow-top-navigation` or
 *   `allow-popups`). The main frame never navigates to extension content;
 *   the backend injected the CSP and the one-time bootstrap credential.
 * - P7b: the open passes this window's resource base (`./resource-base`),
 *   so the document's own files under `ui/` load as sub-resources through a
 *   capability the backend put in its `<base href>`.
 * - The port: the first hello from this iframe's window with this
 *   document's credential is accepted (once); anything else is ignored.
 *   Then `frame/ready`, calls forwarded to `extensions_frame_call`,
 *   `frame/context` on theme, language, workspace or conversation changes
 *   (the iframe is not rebuilt), and `frame/resize` clamped to the panel.
 * - When the extension's activation moves on, or the panel goes away, the
 *   port gets `frame/revoked` and is closed; late answers are dropped; the
 *   registration is closed on unmount.
 * - Mount calls (plan §8.5: a file viewer's `fileViewer/read` and
 *   `fileViewer/write`, a timeline item's `timelineItem/read`): when the
 *   mount point that renders the panel provides answers for them
 *   (`MountFrameCallsProvider`), the bridge answers them in this window and
 *   `frame/ready` lists them; they never reach the backend.
 * - A Windows desktop window of a remote workspace shows "open this
 *   workspace in a browser" instead: there the webview may hand the iframe
 *   the local IPC (plan §8.4 "Windows 桌面上的已知差异").
 */

import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useLocale, useTranslations } from "next-intl"
import { AlertCircle, Globe, Loader2 } from "lucide-react"

import {
  clampFrameHeight,
  FRAME_API_VERSION,
  FrameBridge,
  isFrameHello,
  PANEL_MAX_HEIGHT,
} from "@/components/extensions/frame/bridge"
import {
  buildFrameContext,
  useFrameTheme,
} from "@/components/extensions/frame/frame-context"
import { resolveFrameResourceBase } from "@/components/extensions/frame/resource-base"
import {
  MOUNT_FRAME_METHODS,
  useMountFrameCalls,
  type MountFrameCallHandler,
} from "@/components/extensions/mounts/frame-calls"
import type { ExtensionPanelRenderProps } from "@/components/extensions/panel-props"
import { Button } from "@/components/ui/button"
import { detectPlatform } from "@/hooks/use-platform"
import { toErrorMessage } from "@/lib/app-error"
import { callFrame, closeFrame, openFrame } from "@/lib/extensions/api"
import { EXT_ERROR_CODES, extErrorOf } from "@/lib/extensions/errors"
import { resolveLocalizedText } from "@/lib/extensions/text"
import type { FrameDocument, PanelContext } from "@/lib/extensions/types.gen"
import { getActiveRemoteConnectionId, isDesktop } from "@/lib/transport"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useExtensionsStore } from "@/stores/extensions-store"

export type ExtensionFramePanelProps = ExtensionPanelRenderProps

/** The iframe's sandbox: scripts and forms, nothing else. */
const FRAME_SANDBOX = "allow-scripts allow-forms"

/**
 * Whether this window must not show iframe panels: a Windows desktop window
 * of a remote workspace, until the Windows check of plan §8.4 passes.
 */
function framesBlockedInThisWindow(): boolean {
  return (
    isDesktop() &&
    getActiveRemoteConnectionId() !== null &&
    detectPlatform() === "windows"
  )
}

export function ExtensionFramePanel(props: ExtensionFramePanelProps) {
  if (framesBlockedInThisWindow()) {
    return (
      <OpenInBrowserNote
        panelKey={props.view.key}
        className={props.className}
      />
    )
  }
  return <FramePanel {...props} />
}

/** `methods` with the mount calls added (once each). */
function withMountMethods(methods: readonly string[]): string[] {
  const merged = [...methods]
  for (const method of MOUNT_FRAME_METHODS) {
    if (!merged.includes(method)) merged.push(method)
  }
  return merged
}

/** One `openFrame` attempt's result. */
interface Loaded {
  attempt: number
  document: FrameDocument | null
  error: string | null
}

function FramePanel({
  view,
  extension,
  placement,
  context,
  className,
}: ExtensionFramePanelProps) {
  const t = useTranslations("extensions.FR")
  const locale = useLocale()
  const theme = useFrameTheme()
  const panelKey = view.key
  const instance = extension.instance

  const folderId = context?.folderId ?? null
  const conversationId = context?.conversationId ?? null
  const folder = useAppWorkspaceStore((state) =>
    folderId === null
      ? null
      : (state.allFolders.find((entry) => String(entry.id) === folderId) ??
        null)
  )
  const conversation = useAppWorkspaceStore((state) =>
    conversationId === null
      ? null
      : (state.conversations.find(
          (entry) => String(entry.id) === conversationId
        ) ?? null)
  )
  const currentActivation = useExtensionsStore(
    (state) => state.extensions.get(instance)?.activation ?? null
  )
  // The mount point's answers to the mount calls, if it gives any; read
  // when a call comes in, so a newer handler is the one used.
  const mountCalls = useMountFrameCalls()
  const mountCallsRef = useRef<MountFrameCallHandler | null>(mountCalls)

  const folderName = folder?.name ?? null
  const folderPath = folder?.path ?? null
  const conversationTitle = conversation?.title ?? null
  const frameContext = useMemo(
    () =>
      buildFrameContext({
        theme,
        locale,
        workspace:
          folderId !== null && folderName !== null && folderPath !== null
            ? { folderId, name: folderName, path: folderPath }
            : null,
        conversation:
          conversationId !== null
            ? conversationTitle
              ? { conversationId, title: conversationTitle }
              : { conversationId }
            : null,
      }),
    [
      theme,
      locale,
      folderId,
      folderName,
      folderPath,
      conversationId,
      conversationTitle,
    ]
  )

  const iframeRef = useRef<HTMLIFrameElement | null>(null)
  const bridgeRef = useRef<FrameBridge | null>(null)
  const frameContextRef = useRef(frameContext)
  const panelContextRef = useRef<PanelContext | null>(context)

  const [attempt, setAttempt] = useState(0)
  const [loaded, setLoaded] = useState<Loaded>({
    attempt: -1,
    document: null,
    error: null,
  })
  const [requestedHeight, setRequestedHeight] = useState<number | null>(null)

  const loading = loaded.attempt !== attempt
  const frameDocument = loading ? null : loaded.document
  const failure = loading ? null : loaded.error
  const revoked =
    frameDocument !== null && currentActivation !== frameDocument.activation
  const height =
    requestedHeight === null
      ? null
      : clampFrameHeight(requestedHeight, PANEL_MAX_HEIGHT[placement])

  useEffect(() => {
    panelContextRef.current = context
  }, [context])

  useEffect(() => {
    mountCallsRef.current = mountCalls
  }, [mountCalls])

  // Context changes go over the port; the iframe is never rebuilt for them.
  useEffect(() => {
    frameContextRef.current = frameContext
    bridgeRef.current?.pushContext(frameContext)
  }, [frameContext])

  // Fetch the document and register the frame; close the registration when
  // the panel goes away (or a newer attempt replaces this one).
  useEffect(() => {
    let disposed = false
    let opened: FrameDocument | null = null
    resolveFrameResourceBase()
      .then((resourceBase) => {
        // Gone before the open: nothing to register.
        if (disposed) return null
        return openFrame(panelKey, resourceBase)
      })
      .then(
        (doc) => {
          if (!doc) return
          if (disposed) {
            void closeFrame(doc.frameId).catch(() => undefined)
            return
          }
          opened = doc
          setLoaded({ attempt, document: doc, error: null })
        },
        (error: unknown) => {
          if (disposed) return
          setLoaded({
            attempt,
            document: null,
            error: extErrorOf(error)?.message ?? toErrorMessage(error),
          })
        }
      )
    return () => {
      disposed = true
      if (opened) {
        void closeFrame(opened.frameId).catch(() => undefined)
      }
    }
  }, [panelKey, attempt])

  // Accept this document's port, once, from this iframe only. A layout
  // effect: the listener is in place in the same task that commits the
  // iframe, before its document can load and post its one hello.
  useLayoutEffect(() => {
    if (!frameDocument) return
    const doc = frameDocument
    let bridge: FrameBridge | null = null
    const onMessage = (event: MessageEvent) => {
      if (bridge) return
      const frameWindow = iframeRef.current?.contentWindow
      if (!frameWindow || event.source !== frameWindow) return
      if (!isFrameHello(event.data, doc.credential)) return
      const port = event.ports[0] as MessagePort | undefined
      if (!port) return
      window.removeEventListener("message", onMessage)
      const servesMountCalls = mountCallsRef.current !== null
      bridge = new FrameBridge({
        port,
        ready: {
          api: FRAME_API_VERSION,
          instance: doc.instance,
          panel: doc.panel,
          frameId: doc.frameId,
          methods: servesMountCalls
            ? withMountMethods(doc.methods)
            : doc.methods,
          context: frameContextRef.current,
        },
        panelContext: () => panelContextRef.current,
        call: callFrame,
        onResize: setRequestedHeight,
        isCurrent: () =>
          (useExtensionsStore.getState().extensions.get(doc.instance)
            ?.activation ?? null) === doc.activation,
        mountCalls: servesMountCalls
          ? (method, params) => {
              const handler = mountCallsRef.current
              return handler
                ? handler(method, params)
                : Promise.reject({
                    code: EXT_ERROR_CODES.methodNotFound,
                    message: `${method} is not served here`,
                  })
            }
          : undefined,
      })
      bridgeRef.current = bridge
      bridge.start()
    }
    window.addEventListener("message", onMessage)
    return () => {
      window.removeEventListener("message", onMessage)
      if (bridge) {
        const current =
          useExtensionsStore.getState().extensions.get(doc.instance)
            ?.activation ?? null
        bridge.revoke(current === doc.activation ? "closed" : "deactivated")
        if (bridgeRef.current === bridge) bridgeRef.current = null
      }
    }
  }, [frameDocument])

  // The extension was disabled, updated or reloaded: the port is done.
  useEffect(() => {
    if (revoked) bridgeRef.current?.revoke("deactivated")
  }, [revoked])

  const title = resolveLocalizedText(view.panel.title, locale)

  return (
    <div
      data-panel-key={panelKey}
      className={cn("relative h-full min-h-0 overflow-auto", className)}
    >
      {frameDocument && !revoked ? (
        <iframe
          ref={iframeRef}
          title={title}
          srcDoc={frameDocument.html}
          sandbox={FRAME_SANDBOX}
          referrerPolicy="no-referrer"
          className="block w-full border-0 bg-transparent"
          style={{ height: height ?? "100%", minHeight: "100%" }}
        />
      ) : null}
      {loading ? (
        <PanelMessage
          icon={<Loader2 className="size-4 animate-spin" aria-hidden />}
        >
          {t("loading")}
        </PanelMessage>
      ) : null}
      {failure !== null ? (
        <PanelMessage icon={<AlertCircle className="size-4" aria-hidden />}>
          <span>{t("loadFailed")}</span>
          <span className="max-w-full break-words text-muted-foreground/80">
            {failure}
          </span>
          <Button
            variant="outline"
            size="sm"
            onClick={() => setAttempt((value) => value + 1)}
          >
            {t("retry")}
          </Button>
        </PanelMessage>
      ) : null}
      {revoked ? <PanelMessage>{t("revoked")}</PanelMessage> : null}
    </div>
  )
}

function PanelMessage({
  icon,
  children,
}: {
  icon?: ReactNode
  children: ReactNode
}) {
  return (
    <div
      role="status"
      className="flex h-full min-h-0 flex-col items-center justify-center gap-2 p-6 text-center text-xs text-muted-foreground"
    >
      {icon}
      {children}
    </div>
  )
}

function OpenInBrowserNote({
  panelKey,
  className,
}: {
  panelKey: string
  className?: string
}) {
  const t = useTranslations("extensions.FR")
  return (
    <div
      data-panel-key={panelKey}
      role="status"
      className={cn(
        "flex h-full min-h-0 flex-col items-center justify-center gap-2 p-6 text-center text-xs text-muted-foreground",
        className
      )}
    >
      <Globe className="size-5" aria-hidden />
      <span className="font-medium text-foreground">
        {t("openInBrowser.title")}
      </span>
      <span className="max-w-sm">{t("openInBrowser.description")}</span>
    </div>
  )
}
