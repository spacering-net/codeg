"use client"

/**
 * A json-render panel's body, loaded on demand (`./index.tsx`): json-render,
 * zod and the components weigh about 200 KB gzipped.
 *
 * The components are the chat cards' (`jsonRenderComponents`: json-render's
 * shadcn set with Codeg's `Link`, which never navigates the main window, plus
 * the charts). The state lives in the panel's own store (`./panel-store`),
 * which checks every spec, state and write before the renderer sees it.
 *
 * Actions: `codeg.request` goes to the extension's process
 * (`panel/request`) with the window's context; the other `codeg.*` actions
 * are done here (`./host-actions`). json-render's `ActionProvider` takes its
 * handlers once, at mount, so they read the panel through a ref. They catch
 * their own errors (a toast), drop a second press of the same action while
 * the first still runs, and do nothing while the panel is hidden (a hidden
 * tab stays mounted; nothing there is a click).
 */

import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react"
import { useTranslations } from "next-intl"
import { X } from "lucide-react"
import { toast } from "sonner"
import {
  ActionProvider,
  Renderer,
  StateProvider,
  ValidationProvider,
  VisibilityProvider,
  defineRegistry,
  useActions,
} from "@json-render/react"

import {
  MAX_PANEL_ELEMENTS,
  PANEL_WORK_BUDGET,
} from "@/components/extensions/declarative-panel/budget"
import {
  HOST_ACTION,
  HOST_ACTION_NAMES,
  actionKey,
  idParam,
  isGiven,
  textParam,
  urlTarget,
  type HostActionName,
} from "@/components/extensions/declarative-panel/host-actions"
import {
  createPanelStore,
  type PanelNotice,
  type PanelProblem,
  type PanelStore,
} from "@/components/extensions/declarative-panel/panel-store"
import type { ExtensionPanelRenderProps } from "@/components/extensions/panel-props"
import { jsonRenderComponents } from "@/components/message/json-render-block"
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/button"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useAuxTabActive } from "@/hooks/use-aux-tab-active"
import { personalAgentConversationTarget, workTaskGet } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { panelRequest } from "@/lib/extensions/api"
import {
  requestComposerDraft,
  type ComposerDraftTarget,
} from "@/lib/extensions/composer-draft"
import { unwrapCallOutcome } from "@/lib/extensions/errors"
import { jsonRenderCatalog } from "@/lib/json-render/catalog"
import { openInSystemBrowser, openWithOsHandler } from "@/lib/link-open"
import { copyTextToClipboard } from "@/lib/utils"
import { requestTasksFocus } from "@/lib/workbench-focus"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { useTabActions } from "@/stores/tab-store"

const { registry } = defineRegistry(jsonRenderCatalog, {
  components: jsonRenderComponents,
})

export type DeclarativePanelRendererProps = Omit<
  ExtensionPanelRenderProps,
  "className"
>

type Params = Record<string, unknown>

export default function DeclarativePanelRenderer({
  view,
  extension,
  placement,
  context,
}: DeclarativePanelRendererProps) {
  const t = useTranslations("extensions.U5")
  // One store for the panel's life: the host remounts the panel when its
  // activation changes.
  const [store] = useState(() => createPanelStore(view.spec, view.state))
  // What the process sends next goes through the same store. Before paint,
  // so a new spec is never drawn with the old state.
  useLayoutEffect(() => {
    store.load(view.spec, view.state)
  }, [store, view.spec, view.state])
  const status = useSyncExternalStore(
    store.subscribeStatus,
    store.getStatus,
    store.getStatus
  )

  const tabActive = useAuxTabActive(view.key)
  const onScreen = placement === "page" || tabActive
  const run = usePanelActions({
    store,
    panelKey: view.key,
    instance: extension.instance,
    context,
    onScreen,
  })
  const runRef = useRef(run)
  useEffect(() => {
    runRef.current = run
  })
  const handlers = useMemo(
    () =>
      Object.fromEntries(
        HOST_ACTION_NAMES.map(
          (name): [string, (params: Params) => Promise<void>] => [
            name,
            (params: Params) => runRef.current(name, params ?? {}),
          ]
        )
      ),
    []
  )

  if (status.problem) return <ProblemNote problem={status.problem} />
  if (!status.spec) {
    return (
      <p className="py-6 text-center text-xs text-muted-foreground">
        {t("empty")}
      </p>
    )
  }
  return (
    <div className="flex min-w-0 flex-col gap-2" data-json-render="">
      {status.notice ? (
        <NoticeBar notice={status.notice} onDismiss={store.dismissNotice} />
      ) : null}
      <StateProvider store={store}>
        <VisibilityProvider>
          <ValidationProvider>
            <ActionProvider handlers={handlers}>
              <Renderer spec={status.spec} registry={registry} />
              <PanelConfirmation />
            </ActionProvider>
          </ValidationProvider>
        </VisibilityProvider>
      </StateProvider>
    </div>
  )
}

interface PanelActionsInput {
  store: PanelStore
  panelKey: ExtensionPanelRenderProps["view"]["key"]
  instance: ExtensionPanelRenderProps["extension"]["instance"]
  context: ExtensionPanelRenderProps["context"]
  onScreen: boolean
}

/** The one place a panel's host action runs. Never rejects. */
function usePanelActions({
  store,
  panelKey,
  instance,
  context,
  onScreen,
}: PanelActionsInput): (name: HostActionName, params: Params) => Promise<void> {
  const t = useTranslations("extensions.U5")
  const route = useOptionalWorkbenchRoute()
  const { openTab, openNewConversationTab } = useTabActions()
  const inFlight = useRef(new Set<string>())

  const invalid = () => {
    toast.error(t("action.invalid"))
  }
  const failed = (error: unknown) => {
    console.error("[Extensions] panel action failed:", error)
    toast.error(t("action.failed"), { description: toErrorMessage(error) })
  }

  const request = async (params: Params) => {
    const name = typeof params.name === "string" ? params.name.trim() : ""
    if (!name) return invalid()
    const outcome = await panelRequest({
      key: panelKey,
      name,
      input: params.input,
      context,
    })
    const value = unwrapCallOutcome(outcome)
    if (typeof params.resultPath === "string" && params.resultPath !== "") {
      // Through the store: the same path guard and budget as any write.
      store.set(params.resultPath, value === undefined ? null : value)
    }
  }

  const openConversation = async (params: Params) => {
    const id = idParam(params.conversationId)
    if (id === null) return invalid()
    if (!route) return void toast.error(t("action.unavailable"))
    const target = await personalAgentConversationTarget(id)
    route.openConversations()
    openTab(
      target.folder_id,
      target.conversation_id,
      target.agent_type,
      false,
      target.title ?? undefined
    )
  }

  const openFolder = async (params: Params) => {
    const id = idParam(params.folderId)
    if (id === null) return invalid()
    if (!route) return void toast.error(t("action.unavailable"))
    // As a new worktree opens (`branch-dropdown.tsx`): into the workspace,
    // then a draft conversation in it.
    const folder = await useAppWorkspaceStore
      .getState()
      .addFolderToWorkspaceById(id)
    route.openConversations()
    openNewConversationTab(folder.id, folder.path)
  }

  const openTask = async (params: Params) => {
    const id = idParam(params.taskId)
    if (id === null) return invalid()
    if (!route) return void toast.error(t("action.unavailable"))
    // The board has no entry point for one task: it opens on the task's
    // project, the way a task made from a message is shown.
    const task = await workTaskGet(id)
    requestTasksFocus({ folderId: task.folder_id })
    route.setRoute("tasks")
  }

  const draftMessage = (params: Params) => {
    const text = textParam(params.text)
    if (text === null) return invalid()
    let target: ComposerDraftTarget = { kind: "active" }
    if (isGiven(params.conversationId)) {
      const id = idParam(params.conversationId)
      if (id === null) return invalid()
      target = { kind: "conversation", conversationId: id }
    }
    if (!requestComposerDraft(target, text, instance)) {
      toast.info(t("action.noComposer"))
    }
  }

  // Synchronous up to the open: in a browser `window.open` must run inside
  // the click.
  const openUrl = (params: Params) => {
    const target = urlTarget(params.url)
    if (target === null) {
      toast.error(t("action.unsupportedUrl"))
      return
    }
    const opening =
      target.kind === "browser"
        ? openInSystemBrowser(target.url)
        : openWithOsHandler(target.url)
    return opening.catch(failed)
  }

  const copy = async (params: Params) => {
    const text = textParam(params.text)
    if (text === null) return invalid()
    if (await copyTextToClipboard(text)) toast.success(t("action.copied"))
    else toast.error(t("action.copyFailed"))
  }

  return async (name, params) => {
    // A hidden tab stays mounted; no click comes from there.
    if (!onScreen) return
    const key = actionKey(name, params)
    if (inFlight.current.has(key)) return
    inFlight.current.add(key)
    try {
      switch (name) {
        case HOST_ACTION.request:
          return await request(params)
        case HOST_ACTION.openConversation:
          return await openConversation(params)
        case HOST_ACTION.openFolder:
          return await openFolder(params)
        case HOST_ACTION.openTask:
          return await openTask(params)
        case HOST_ACTION.draftMessage:
          return draftMessage(params)
        case HOST_ACTION.openUrl:
          return await openUrl(params)
        case HOST_ACTION.copy:
          return await copy(params)
      }
    } catch (error) {
      failed(error)
    } finally {
      inFlight.current.delete(key)
    }
  }
}

function ProblemNote({ problem }: { problem: PanelProblem }) {
  const t = useTranslations("extensions.U5")
  let reason = t("problem.invalid")
  let detail: string | null = null
  switch (problem.kind) {
    case "invalid":
      if (problem.element !== null) {
        reason = t("problem.invalidElement", { element: problem.element })
      }
      detail = problem.detail
      break
    case "forbidden":
      reason = t("problem.forbidden", { path: problem.at })
      break
    case "cycle":
      reason = t("problem.cycle")
      break
    case "tooManyElements":
      reason = t("problem.tooManyElements", { max: MAX_PANEL_ELEMENTS })
      break
    case "overBudget":
      reason = t("problem.overBudget", { max: PANEL_WORK_BUDGET })
      break
  }
  return (
    <div
      role="alert"
      data-ext-panel-problem={problem.kind}
      className="flex flex-col gap-1 rounded-md bg-destructive/15 px-3 py-2 text-xs"
    >
      <p className="font-medium text-destructive">{t("problem.title")}</p>
      <p className="wrap-anywhere text-muted-foreground">{reason}</p>
      {detail ? (
        <p className="font-mono wrap-anywhere text-muted-foreground">
          {detail}
        </p>
      ) : null}
    </div>
  )
}

function NoticeBar({
  notice,
  onDismiss,
}: {
  notice: PanelNotice
  onDismiss: () => void
}) {
  const t = useTranslations("extensions.U5")
  return (
    <div
      role="status"
      data-ext-panel-notice={notice.kind}
      className="flex items-start gap-2 rounded-md bg-muted px-2.5 py-1.5 text-xs text-muted-foreground"
    >
      <span className="min-w-0 flex-1 wrap-anywhere">
        {notice.kind === "forbidden"
          ? t("notice.forbidden", { path: notice.at })
          : t("notice.overBudget")}
      </span>
      <button
        type="button"
        aria-label={t("notice.dismiss")}
        onClick={onDismiss}
        className="shrink-0 rounded-sm text-muted-foreground hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
      >
        <X className="size-3.5" aria-hidden />
      </button>
    </div>
  )
}

/** json-render's confirmation (an action bound with `confirm`), drawn as
 *  Codeg draws one: the library's own dialog has no theme. */
function PanelConfirmation() {
  const t = useTranslations("extensions.U5")
  const { pendingConfirmation, confirm, cancel } = useActions()
  const asked = pendingConfirmation?.action.confirm
  return (
    <AlertDialog
      open={asked != null}
      onOpenChange={(open) => {
        if (!open) cancel()
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{asked?.title ?? ""}</AlertDialogTitle>
          <AlertDialogDescription>
            {asked?.message ?? ""}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>
            {asked?.cancelLabel ?? t("confirm.cancel")}
          </AlertDialogCancel>
          <Button
            variant={asked?.variant === "danger" ? "destructive" : "default"}
            onClick={confirm}
          >
            {asked?.confirmLabel ?? t("confirm.confirm")}
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
