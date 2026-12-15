"use client"

/**
 * The methods an iframe panel calls on the window that shows it
 * (`codeg_extension::frame::WINDOW_METHODS`, API 1.2), answered here and
 * never sent to the backend (a backend event would reach every window):
 *
 * - `ui/openUrl {url}`: Codeg asks first, in its own dialog naming the
 *   extension and the whole address, with "always allow <site>" for a web
 *   address; a site always allowed (kept with the extension's install record,
 *   `extensions_set_open_url_origin`, out of the extension's reach) opens at
 *   once. http(s) goes to the system browser, `mailto:` / `tel:` to the
 *   system's handler (asked every time); anything else is refused. One
 *   question per frame: a newer call takes the older one's place (which
 *   answers `{opened: false}`), as does the frame going away. The answer
 *   is the one to the question on screen when it was given.
 * - `ui/open {kind, id}`: a conversation, task or folder, as the declarative
 *   actions show them (`../open-target`).
 * - `ui/launchPanel {panel, placement?, launch?}`: one of the extension's
 *   own panels, with `launch` for an iframe panel (`./launch`).
 * - `ui/setPageAction {id, badge?, disabled?, busy?}` (API 1.3): the state
 *   of one of the page's header actions (`./page-actions`). Only the frame
 *   shown as the extension page, for an action its panel declares; a field
 *   left out keeps its value; a badge is a non-negative integer (0 or
 *   `null` removes it).
 *
 * The bridge lets none of them through once the frame is revoked.
 */

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  idParam,
  urlTarget,
  type UrlTarget,
} from "@/components/extensions/declarative-panel/host-actions"
import type { FrameWindowCallHandler } from "@/components/extensions/frame/bridge"
import { setPageActionState } from "@/components/extensions/frame/page-actions"
import {
  launchExtensionPanel,
  openConversationById,
  openFolderById,
  openTaskById,
  type PanelOpeners,
} from "@/components/extensions/open-target"
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { useOptionalAuxPanelTabs } from "@/contexts/aux-panel-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { getOpenUrlOrigins, setOpenUrlOrigin } from "@/lib/extensions/api"
import { EXT_ERROR_CODES } from "@/lib/extensions/errors"
import type {
  ExtError,
  InstanceId,
  OpenUrlResult,
  PanelKey,
  PanelPlacement,
} from "@/lib/extensions/types.gen"
import { openInSystemBrowser, openWithOsHandler } from "@/lib/link-open"

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function extError(
  code: keyof typeof EXT_ERROR_CODES,
  message: string
): ExtError {
  return { code: EXT_ERROR_CODES[code], message }
}

function openUrlTarget(target: UrlTarget): Promise<void> {
  return target.kind === "browser"
    ? openInSystemBrowser(target.url)
    : openWithOsHandler(target.url)
}

/** The `ui/openUrl` question on screen. */
interface OpenUrlPrompt {
  target: UrlTarget
  /** The web site offered for "always allow"; `null` for `mailto:` /
   *  `tel:` (asked every time). */
  origin: string | null
  resolve: (result: OpenUrlResult) => void
  reject: (error: unknown) => void
}

/** What `ui/setPageAction` may change: the page's panel and the ids of the
 *  actions it declares. Only for the frame shown as the extension page. */
export interface FramePageActions {
  panelKey: PanelKey
  actionIds: readonly string[]
}

/** `ui/setPageAction`'s params as a patch, or `null` when they are wrong. */
function pageActionPatch(params: Record<string, unknown>): {
  id: string
  patch: { badge?: number | null; disabled?: boolean; busy?: boolean }
} | null {
  const { id, badge, disabled, busy } = params
  if (typeof id !== "string" || id === "") return null
  const badgeOk =
    badge === undefined ||
    badge === null ||
    (typeof badge === "number" && Number.isSafeInteger(badge) && badge >= 0)
  // `null` is a field left out (as the Rust type reads it).
  const flagOk = (value: unknown) =>
    value === undefined || value === null || typeof value === "boolean"
  if (!badgeOk || !flagOk(disabled) || !flagOk(busy)) return null
  const patch: { badge?: number | null; disabled?: boolean; busy?: boolean } =
    {}
  if (badge !== undefined) patch.badge = badge as number | null
  if (typeof disabled === "boolean") patch.disabled = disabled
  if (typeof busy === "boolean") patch.busy = busy
  return { id, patch }
}

export interface FrameWindowCalls {
  /** Answers the frame's window calls. */
  handle: FrameWindowCallHandler
  /** The `ui/openUrl` question, when one is open. */
  dialog: ReactNode
  /** Closes the question still open, answered `{opened: false}` (the frame
   *  went away). */
  dismiss: () => void
}

/**
 * The window calls of one frame of `instance` (named `name` to the user).
 * `page`: the page's actions when the frame is the one shown as the
 * extension page, else `null` (`ui/setPageAction` is refused).
 */
export function useFrameWindowCalls(
  instance: InstanceId,
  name: string,
  page: FramePageActions | null = null
): FrameWindowCalls {
  const t = useTranslations("extensions.FR")
  const route = useOptionalWorkbenchRoute()
  // The width-free part: a frame does not re-render on each drag step.
  const aux = useOptionalAuxPanelTabs()
  // Read when a call comes in: the latest route and side panel.
  const openersRef = useRef<PanelOpeners>({ route, aux })
  useEffect(() => {
    openersRef.current = { route, aux }
  }, [route, aux])
  const pageRef = useRef(page)
  useEffect(() => {
    pageRef.current = page
  }, [page])

  const [prompt, setPrompt] = useState<OpenUrlPrompt | null>(null)
  const promptRef = useRef<OpenUrlPrompt | null>(null)

  const show = useCallback((next: OpenUrlPrompt | null) => {
    const previous = promptRef.current
    promptRef.current = next
    setPrompt(next)
    // A newer question (or none) takes the older one's place.
    if (previous && previous !== next) previous.resolve({ opened: false })
  }, [])

  const dismiss = useCallback(() => show(null), [show])

  const openUrl = useCallback(
    async (params: unknown, live: () => boolean): Promise<OpenUrlResult> => {
      const target = urlTarget(isRecord(params) ? params.url : undefined)
      if (!target) {
        throw extError(
          "invalidParams",
          "ui/openUrl: only http(s), mailto and tel URLs open"
        )
      }
      const origin =
        target.kind === "browser" ? new URL(target.url).origin : null
      if (origin) {
        const allowed = await getOpenUrlOrigins(instance).catch(
          (error: unknown) => {
            console.error("[Extensions] allowed sites unread:", error)
            return [] as string[]
          }
        )
        // The frame went away during the lookup: nothing opens or asks.
        if (!live()) return { opened: false }
        if (allowed.includes(origin)) {
          await openUrlTarget(target)
          return { opened: true }
        }
      }
      return new Promise<OpenUrlResult>((resolve, reject) => {
        show({ target, origin, resolve, reject })
      })
    },
    [instance, show]
  )

  const handle = useCallback<FrameWindowCallHandler>(
    async (method, params, live, frameId) => {
      if (method === "ui/openUrl") return openUrl(params, live)
      if (!isRecord(params)) {
        throw extError("invalidParams", `${method}: params must be an object`)
      }
      if (method === "ui/setPageAction") {
        const page = pageRef.current
        if (!page) {
          throw extError(
            "unavailable",
            "ui/setPageAction: only the frame shown as the extension's page has page actions"
          )
        }
        const update = pageActionPatch(params)
        if (!update) {
          throw extError(
            "invalidParams",
            "ui/setPageAction: `id` is an action id; `badge` a non-negative integer or null; `disabled` and `busy` booleans"
          )
        }
        if (!page.actionIds.includes(update.id)) {
          throw extError(
            "notFound",
            `ui/setPageAction: the panel has no action ${update.id}`
          )
        }
        if (
          !setPageActionState(page.panelKey, frameId, update.id, update.patch)
        ) {
          throw extError(
            "unavailable",
            "ui/setPageAction: this frame is not the page's connected frame"
          )
        }
        return {}
      }
      if (method === "ui/open") {
        const id = idParam(params.id)
        const { kind } = params
        if (
          id === null ||
          (kind !== "conversation" && kind !== "task" && kind !== "folder")
        ) {
          throw extError(
            "invalidParams",
            "ui/open: `kind` is conversation, task or folder; `id` its id"
          )
        }
        const route = openersRef.current.route
        if (!route) {
          throw extError("unavailable", "ui/open: this window cannot show it")
        }
        if (kind === "conversation") await openConversationById(route, id)
        else if (kind === "task") await openTaskById(route, id)
        else await openFolderById(route, id)
        return {}
      }
      // `ui/launchPanel`
      const panel = typeof params.panel === "string" ? params.panel.trim() : ""
      const given = params.placement
      const placement: PanelPlacement | undefined =
        given === "workspace" || given === "page" ? given : undefined
      if (!panel || (placement === undefined && given != null)) {
        throw extError(
          "invalidParams",
          "ui/launchPanel: `panel` is needed; `placement` is workspace or page"
        )
      }
      const refusal = launchExtensionPanel(
        instance,
        { panel, placement, launch: params.launch },
        openersRef.current
      )
      if (refusal === null) return {}
      throw refusal === "noPanel"
        ? extError("notFound", `ui/launchPanel: no panel ${panel}`)
        : refusal === "tooLarge"
          ? extError(
              "invalidParams",
              "ui/launchPanel: `launch` is over 4096 bytes of JSON"
            )
          : extError(
              "unavailable",
              "ui/launchPanel: the panel cannot open there in this window"
            )
    },
    [instance, openUrl]
  )

  // `shown` is the question the answer was given to: one a newer question
  // replaced (already answered `{opened: false}`) gets nothing.
  const answer = (shown: OpenUrlPrompt, open: boolean, always: boolean) => {
    const current = promptRef.current
    if (!current || current !== shown) return
    promptRef.current = null
    setPrompt(null)
    if (!open) {
      current.resolve({ opened: false })
      return
    }
    // Right in the click: in a browser `window.open` must run inside it.
    openUrlTarget(current.target).then(
      () => current.resolve({ opened: true }),
      (error: unknown) =>
        current.reject(
          extError(
            "unavailable",
            error instanceof Error ? error.message : String(error)
          )
        )
    )
    if (always && current.origin) {
      setOpenUrlOrigin(instance, current.origin, true).catch(
        (error: unknown) => {
          console.error("[Extensions] could not allow the site:", error)
          toast.error(t("openUrl.rememberFailed"))
        }
      )
    }
  }

  const dialog = <OpenUrlDialog prompt={prompt} name={name} onAnswer={answer} />

  return { handle, dialog, dismiss }
}

function OpenUrlDialog({
  prompt,
  name,
  onAnswer,
}: {
  prompt: OpenUrlPrompt | null
  name: string
  onAnswer: (shown: OpenUrlPrompt, open: boolean, always: boolean) => void
}) {
  const t = useTranslations("extensions.FR")
  const [always, setAlways] = useState(false)
  // A new question starts unticked (React's "storing information from
  // previous renders").
  const [shown, setShown] = useState<OpenUrlPrompt | null>(prompt)
  if (shown !== prompt) {
    setShown(prompt)
    setAlways(false)
  }
  // The frame kept mounted but hidden (an extension page behind another):
  // the question is drawn closed, still unanswered, until it is shown.
  const hostHidden = useOverlayHostHidden()
  return (
    <AlertDialog
      open={prompt !== null && !hostHidden}
      onOpenChange={(open) => {
        if (!open && prompt) onAnswer(prompt, false, false)
      }}
    >
      <AlertDialogContent data-ext-open-url="">
        <AlertDialogHeader>
          <AlertDialogTitle>{t("openUrl.title")}</AlertDialogTitle>
          <AlertDialogDescription>
            {t("openUrl.description", { name })}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <p className="max-h-32 overflow-auto rounded-md bg-muted px-2.5 py-1.5 font-mono text-xs break-all select-text">
          {prompt?.target.url ?? ""}
        </p>
        {prompt?.origin ? (
          <label className="flex items-center gap-2 text-sm">
            <Checkbox
              checked={always}
              onCheckedChange={(checked) => setAlways(checked === true)}
            />
            <span className="min-w-0 break-all">
              {t("openUrl.always", { origin: prompt.origin })}
            </span>
          </label>
        ) : null}
        <AlertDialogFooter>
          <AlertDialogCancel>{t("openUrl.cancel")}</AlertDialogCancel>
          <Button onClick={() => prompt && onAnswer(prompt, true, always)}>
            {t("openUrl.open")}
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
