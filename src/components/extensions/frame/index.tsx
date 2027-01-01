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
 * - Window calls (API 1.2: `ui/openUrl`, `ui/open`, `ui/launchPanel`;
 *   1.3: `ui/setPageAction`; `./window-calls`): answered in this window for
 *   every frame and listed in `frame/ready`; never sent to the backend. A
 *   launch of this panel in this placement (`./launch`), when this is where
 *   launches open it (`launchTarget`), reaches the frame as
 *   `FrameContext.launch`: in `frame/ready` when it connects after the
 *   launch, else in a `frame/context`.
 * - Page header actions (API 1.3, `./page-actions`): the frame shown as the
 *   extension page (`placement` page and `launchTarget`) is the page's
 *   connected frame from its `frame/ready` until it is rebuilt, revoked or
 *   closed; the window's chrome sends it `frame/action` and shows the state
 *   it sets.
 * - File drags (API 1.8, `./file-drag`): on the desktop, a frame that asked
 *   (`frame/watchFileDrag`) is told of files dragged from the system over it
 *   (`frame/fileDrag`), which its document gets no DOM events for.
 * - The iframe may write to the clipboard (`allow="clipboard-write"`), on
 *   the user's gesture as the browser rules.
 * - Mount calls (plan §8.5: a file viewer's `fileViewer/read` and
 *   `fileViewer/write`, a timeline item's `timelineItem/read`): when the
 *   mount point that renders the panel provides answers for them
 *   (`MountFrameCallsProvider`), the bridge answers them in this window and
 *   `frame/ready` lists them; they never reach the backend.
 * - A Windows desktop window of a remote workspace shows "open this
 *   workspace in a browser" instead: there the webview may hand the iframe
 *   the local IPC (plan §8.4 "Windows 桌面上的已知差异").
 * - In a browser, a document opened with a resource base that has scripts of
 *   its own and sends no hello within `FRAME_HELLO_TIMEOUT_MS` gets a
 *   dismissible note over it (the iframe stays; a late hello still connects
 *   and clears it). It says only that the page has not connected — a page
 *   that does not use the bridge may ignore it — and names the likely cause
 *   when it should have: an authenticating proxy in front of Codeg that
 *   refuses the iframe's resource requests (an opaque-origin document's
 *   module scripts, their imports and `fetch` never carry cookies), so
 *   `GET /api/extensions/frame/*` must be let through. A document without
 *   scripts is never flagged, nor is a desktop window (its resources come
 *   through the desktop itself).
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
import { AlertCircle, Globe, Info, Loader2 } from "lucide-react"

import {
  clampFrameHeight,
  FRAME_API_VERSION,
  FrameBridge,
  isFrameHello,
  PANEL_MAX_HEIGHT,
  withWindowMethods,
  type FrameWindowCallHandler,
} from "@/components/extensions/frame/bridge"
import {
  buildFrameContext,
  useFrameTheme,
  withFrameLaunch,
} from "@/components/extensions/frame/frame-context"
import {
  FrameFileDrag,
  type FrameFileDragWatch,
} from "@/components/extensions/frame/file-drag"
import {
  takeFrameLaunch,
  usePendingFrameLaunch,
} from "@/components/extensions/frame/launch"
import {
  connectPageFrame,
  disconnectPageFrame,
} from "@/components/extensions/frame/page-actions"
import {
  useFrameWindowCalls,
  type FramePageActions,
} from "@/components/extensions/frame/window-calls"
import {
  resolveFrameResourceBase,
  SERVER_FRAME_RESOURCE_PATH,
} from "@/components/extensions/frame/resource-base"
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
import type {
  FrameDocument,
  FrameLaunch,
  PanelContext,
} from "@/lib/extensions/types.gen"
import { getActiveRemoteConnectionId, isDesktop } from "@/lib/transport"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useExtensionsStore } from "@/stores/extensions-store"

export type ExtensionFramePanelProps = ExtensionPanelRenderProps

/** The iframe's sandbox: scripts and forms, nothing else. */
const FRAME_SANDBOX = "allow-scripts allow-forms"

/** The iframe's permissions policy: writing to the clipboard (on the user's
 *  gesture, as the browser rules). */
const FRAME_ALLOW = "clipboard-write"

/**
 * How long the panel's document has to post its hello before the panel says
 * it did not start. The SDK's own `connect` waits as long for `frame/ready`.
 */
export const FRAME_HELLO_TIMEOUT_MS = 10_000

/** A `<script>` element that runs code: any but a JSON data block (such as
 *  the bootstrap Codeg injects). Inline module scripts count: their imports
 *  are files too. */
const CODE_SCRIPT =
  /<script\b(?![^>]*\btype\s*=\s*["']?application\/json)[^>]*>/i

/**
 * Whether a document that never says hello gets the note: in a browser,
 * opened with a resource base (whose requests a sign-in proxy can refuse),
 * with scripts of its own. A page without scripts cannot connect and needs
 * no note.
 */
export function watchesFrameStart(
  html: string,
  resourceBase: string | null,
  desktop: boolean
): boolean {
  return !desktop && resourceBase !== null && CODE_SCRIPT.test(html)
}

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
  /** The resource base the document was opened with (P7b), if any. */
  resourceBase: string | null
}

function FramePanel({
  view,
  extension,
  placement,
  context,
  launchTarget = false,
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
  // The window calls (`ui/openUrl`, …), named after the extension.
  const extensionName =
    resolveLocalizedText(extension.title, locale).trim() || instance
  // The extension page's frame (not the same panel shown elsewhere as a
  // page, such as a file viewer) has the page's header actions.
  const pageFrame = placement === "page" && launchTarget
  const declaredActions = view.panel.actions
  const pageActions = useMemo<FramePageActions | null>(
    () =>
      pageFrame
        ? {
            panelKey,
            actionIds: (declaredActions ?? []).map((action) => action.id),
          }
        : null,
    [pageFrame, panelKey, declaredActions]
  )
  const windowCalls = useFrameWindowCalls(instance, extensionName, pageActions)
  // The frame this panel connected as the page's (`./page-actions`), if any.
  const pageFrameIdRef = useRef<string | null>(null)
  const windowCallsRef = useRef(windowCalls)
  // A launch waiting for this panel here (only where launches open it); the
  // one its frame has (`ready` or a push), sent with every later context of
  // the same frame.
  const launchPlacement = launchTarget ? placement : null
  const pendingLaunch = usePendingFrameLaunch(panelKey, launchPlacement)
  const launchRef = useRef<FrameLaunch | null>(null)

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
    resourceBase: null,
  })
  const [requestedHeight, setRequestedHeight] = useState<number | null>(null)
  // The document that has not said hello in time, and the one whose notice
  // was dismissed; each only counts while it is the one shown.
  const [stalledDocument, setStalledDocument] = useState<FrameDocument | null>(
    null
  )
  const [dismissedStall, setDismissedStall] = useState<FrameDocument | null>(
    null
  )

  // The connected frame's wish to hear of file drags, while it has one.
  const [fileDragWatch, setFileDragWatch] = useState<FrameFileDragWatch | null>(
    null
  )

  const loading = loaded.attempt !== attempt
  const frameDocument = loading ? null : loaded.document
  const failure = loading ? null : loaded.error
  const revoked =
    frameDocument !== null && currentActivation !== frameDocument.activation
  const stalled =
    frameDocument !== null &&
    stalledDocument === frameDocument &&
    dismissedStall !== frameDocument &&
    !revoked
  // Whether this document gets the start watch (a browser, a resource
  // base, script files: what a sign-in proxy in front of Codeg can break).
  const watchStart =
    frameDocument !== null &&
    watchesFrameStart(frameDocument.html, loaded.resourceBase, isDesktop())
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

  useEffect(() => {
    windowCallsRef.current = windowCalls
  })

  // Context changes go over the port; the iframe is never rebuilt for them.
  useEffect(() => {
    frameContextRef.current = frameContext
    bridgeRef.current?.pushContext(
      withFrameLaunch(frameContext, launchRef.current)
    )
  }, [frameContext])

  // A launch while the frame is connected: one `frame/context` with it.
  // Before it connects, the hello takes it into `frame/ready`.
  useEffect(() => {
    const bridge = bridgeRef.current
    if (!pendingLaunch || !launchPlacement || !bridge || bridge.revoked) {
      return
    }
    const launch = takeFrameLaunch(panelKey, launchPlacement)
    if (!launch) return
    launchRef.current = launch
    bridge.pushContext(withFrameLaunch(frameContextRef.current, launch))
  }, [pendingLaunch, panelKey, launchPlacement])

  // Fetch the document and register the frame; close the registration when
  // the panel goes away (or a newer attempt replaces this one).
  useEffect(() => {
    let disposed = false
    let opened: FrameDocument | null = null
    let usedBase: string | null = null
    resolveFrameResourceBase()
      .then((resourceBase) => {
        // Gone before the open: nothing to register.
        if (disposed) return null
        usedBase = resourceBase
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
          setLoaded({
            attempt,
            document: doc,
            error: null,
            resourceBase: usedBase,
          })
        },
        (error: unknown) => {
          if (disposed) return
          setLoaded({
            attempt,
            document: null,
            error: extErrorOf(error)?.message ?? toErrorMessage(error),
            resourceBase: null,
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
    // Ended as soon as the frame says so, not when React next renders.
    let watching: AbortController | null = null
    // No hello in time: say so (the listener stays; a late hello connects).
    const stallTimer = watchStart
      ? window.setTimeout(() => setStalledDocument(doc), FRAME_HELLO_TIMEOUT_MS)
      : undefined
    const onMessage = (event: MessageEvent) => {
      if (bridge) return
      const frameWindow = iframeRef.current?.contentWindow
      if (!frameWindow || event.source !== frameWindow) return
      if (!isFrameHello(event.data, doc.credential)) return
      const port = event.ports[0] as MessagePort | undefined
      if (!port) return
      window.removeEventListener("message", onMessage)
      window.clearTimeout(stallTimer)
      setStalledDocument((current) => (current === doc ? null : current))
      const servesMountCalls = mountCallsRef.current !== null
      launchRef.current = launchPlacement
        ? takeFrameLaunch(panelKey, launchPlacement)
        : null
      const windowCall: FrameWindowCallHandler = (
        method,
        params,
        live,
        frameId
      ) => windowCallsRef.current.handle(method, params, live, frameId)
      const connected = new FrameBridge({
        port,
        ready: {
          api: FRAME_API_VERSION,
          instance: doc.instance,
          panel: doc.panel,
          frameId: doc.frameId,
          methods: withWindowMethods(
            servesMountCalls ? withMountMethods(doc.methods) : doc.methods
          ),
          context: withFrameLaunch(frameContextRef.current, launchRef.current),
        },
        panelContext: () => panelContextRef.current,
        call: callFrame,
        onResize: setRequestedHeight,
        onWatchFileDrag: (on) => {
          if (on === (watching !== null)) return
          watching?.abort()
          watching = on ? new AbortController() : null
          setFileDragWatch(
            watching ? { bridge: connected, signal: watching.signal } : null
          )
        },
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
        windowCalls: windowCall,
      })
      bridge = connected
      bridgeRef.current = connected
      connected.start()
      if (pageFrame) {
        connectPageFrame(panelKey, doc.frameId, (id) =>
          connected.sendAction(id)
        )
        pageFrameIdRef.current = doc.frameId
      }
    }
    window.addEventListener("message", onMessage)
    return () => {
      window.clearTimeout(stallTimer)
      window.removeEventListener("message", onMessage)
      if (bridge) {
        const current =
          useExtensionsStore.getState().extensions.get(doc.instance)
            ?.activation ?? null
        bridge.revoke(current === doc.activation ? "closed" : "deactivated")
        if (bridgeRef.current === bridge) bridgeRef.current = null
        watching?.abort()
        setFileDragWatch(null)
        // The frame's launch, its open question and its page actions' state
        // go with it.
        launchRef.current = null
        windowCallsRef.current.dismiss()
        disconnectPageFrame(panelKey, doc.frameId)
        if (pageFrameIdRef.current === doc.frameId) {
          pageFrameIdRef.current = null
        }
      }
    }
  }, [frameDocument, watchStart, panelKey, launchPlacement, pageFrame])

  // The extension was disabled, updated or reloaded: the port is done.
  useEffect(() => {
    if (!revoked) return
    bridgeRef.current?.revoke("deactivated")
    windowCallsRef.current.dismiss()
    const pageFrameId = pageFrameIdRef.current
    if (pageFrameId !== null) {
      disconnectPageFrame(panelKey, pageFrameId)
      pageFrameIdRef.current = null
    }
  }, [revoked, panelKey])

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
          allow={FRAME_ALLOW}
          referrerPolicy="no-referrer"
          className="block w-full border-0 bg-transparent"
          style={{ height: height ?? "100%", minHeight: "100%" }}
        />
      ) : null}
      {fileDragWatch && frameDocument && !revoked ? (
        <FrameFileDrag iframeRef={iframeRef} watch={fileDragWatch} />
      ) : null}
      {stalled && frameDocument ? (
        <div
          role="status"
          data-ext-frame-stalled=""
          className="absolute inset-x-0 top-0 flex flex-col gap-1.5 border-b border-border bg-background/95 p-3 text-xs text-muted-foreground"
        >
          <span className="flex items-center gap-1.5 font-medium text-foreground">
            <Info className="size-4 shrink-0" aria-hidden />
            {t("stalled.title")}
          </span>
          <span>
            {t("stalled.description", {
              seconds: FRAME_HELLO_TIMEOUT_MS / 1000,
            })}
          </span>
          <span>
            {t("stalled.proxyHint", {
              path: `${SERVER_FRAME_RESOURCE_PATH}*`,
            })}
          </span>
          <span className="flex flex-wrap gap-2 pt-1">
            <Button
              variant="outline"
              size="sm"
              onClick={() => {
                setStalledDocument(null)
                setAttempt((value) => value + 1)
              }}
            >
              {t("retry")}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setDismissedStall(frameDocument)}
            >
              {t("stalled.dismiss")}
            </Button>
          </span>
        </div>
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
      {windowCalls.dialog}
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
