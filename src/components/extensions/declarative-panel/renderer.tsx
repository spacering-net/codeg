"use client"

/**
 * A json-render panel's body, loaded on demand (`./index.tsx`): json-render,
 * zod and the components weigh about 200 KB gzipped.
 *
 * The components are the chat cards' (`jsonRenderComponents`: Codeg's own
 * components where Codeg has one, json-render's shadcn set for the rest,
 * Codeg's `Link`, which never navigates the main window, and the charts),
 * each wrapped to end every event's promise here. The state
 * lives in the panel's own store (`./panel-store`), which checks every
 * spec, state and write before the renderer sees it.
 *
 * Actions: `codeg.request` goes to the extension's process
 * (`panel/request`) with the window's context; the other `codeg.*` actions
 * are done here (`./host-actions`). json-render's `ActionProvider` takes its
 * handlers once, at mount, so they read the panel through a ref, refreshed
 * before any effect (a `watch`) can run. A failed action says so (a toast)
 * and rejects, so json-render runs the binding's `onError` and not its
 * `onSuccess`. An action that is not to happen at all — while the panel is
 * hidden (a hidden tab stays mounted; nothing there is a click) or while
 * the window's place is not known yet (`context` is `null`), a repeat
 * of one still running (the library does not disable a button meanwhile),
 * a request that comes back after the window or the spec moved on — never
 * settles, so neither follow-up of its binding runs either.
 *
 * The window's context (the folder and conversation sent with requests)
 * is also in the state, read-only, at `/codeg/context`: given when the
 * spec is first drawn on screen, then replaced by a new object whenever
 * the folder or the conversation changes while the panel is on screen (on
 * coming back on screen, when it changed meanwhile), and the same object
 * otherwise. A `watch` on it therefore runs once when the panel appears
 * and once per switch: `watch: {"/codeg/context": {action:
 * "codeg.request", …}}` loads what the panel shows for where the window
 * is.
 */

import {
  useCallback,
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
  type ComponentRegistry,
  type ComponentRenderProps,
  type ComponentRenderer,
  type EventHandle,
  type PendingConfirmation,
  type Spec,
} from "@json-render/react"

import {
  MAX_PANEL_ELEMENTS,
  PANEL_WORK_BUDGET,
} from "@/components/extensions/declarative-panel/budget"
import {
  HOST_ACTION,
  HOST_ACTION_NAMES,
  LAUNCH_PANEL_UNPRESSED,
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
import {
  launchExtensionPanel,
  openConversationById,
  openFolderById,
  openTaskById,
} from "@/components/extensions/open-target"
import { useExtensionPanelShown } from "@/components/extensions/panel-context"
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
import { useOptionalAuxPanelTabs } from "@/contexts/aux-panel-context"
import { useOptionalWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useAuxTabActive } from "@/hooks/use-aux-tab-active"
import { toErrorMessage } from "@/lib/app-error"
import { panelRequest } from "@/lib/extensions/api"
import {
  requestComposerDraft,
  type ComposerDraftTarget,
} from "@/lib/extensions/composer-draft"
import { unwrapCallOutcome } from "@/lib/extensions/errors"
import type { PanelContext } from "@/lib/extensions/types.gen"
import { jsonRenderCatalog } from "@/lib/json-render/catalog"
import { openInSystemBrowser, openWithOsHandler } from "@/lib/link-open"
import { copyTextToClipboard } from "@/lib/utils"

/** Where an event's actions end: a failure was shown where it happened (a
 *  toast), a cancelled confirmation needs nothing. */
function settle(result: unknown): void {
  Promise.resolve(result).catch((error: unknown) => {
    console.debug("[Extensions] panel action ended:", error)
  })
}

/** A component whose events' promises end here (see the module comment):
 *  without it, an action that fails with no `onError` would surface as an
 *  unhandled rejection. */
function withPanelEvents(Render: ComponentRenderer): ComponentRenderer {
  function PanelElement(props: ComponentRenderProps) {
    const { emit, on } = props
    const panelEmit = useCallback(
      (event: string) => settle(emit(event)),
      [emit]
    )
    const panelOn = useCallback(
      (event: string): EventHandle => {
        const handle = on(event)
        return { ...handle, emit: () => settle(handle.emit()) }
      },
      [on]
    )
    return <Render {...props} emit={panelEmit} on={panelOn} />
  }
  return PanelElement
}

/** The chat cards' components with the panel's event handling. Without a
 *  prototype: an element `type` such as `constructor` finds nothing. */
const registry: ComponentRegistry = (() => {
  const { registry: base } = defineRegistry(jsonRenderCatalog, {
    components: jsonRenderComponents,
  })
  const wrapped: ComponentRegistry = Object.create(null)
  for (const name of Object.keys(base)) {
    wrapped[name] = withPanelEvents(base[name])
  }
  return wrapped
})()

/** A failure shown as `message` (a toast in the panel's words). */
class PanelActionError extends Error {
  readonly tone: "error" | "info"

  constructor(message: string, tone: "error" | "info" = "error") {
    super(message)
    this.name = "PanelActionError"
    this.tone = tone
  }
}

/** An action that is not to happen: it never settles, so json-render runs
 *  neither its `onSuccess` nor its `onError`. A fresh promise each time,
 *  which nothing keeps once the chain awaiting it is gone. */
function discarded(): Promise<void> {
  return new Promise<void>(() => {})
}

/** The action's result was refused by the store, which said why (its
 *  notice): a failure without a toast. */
class PanelActionRefused extends Error {
  constructor() {
    super("refused")
    this.name = "PanelActionRefused"
  }
}

/** Thrown inside an action that turns out not to be wanted; the action
 *  ends {@link discarded}. */
class PanelActionDiscarded extends Error {
  constructor() {
    super("discarded")
    this.name = "PanelActionDiscarded"
  }
}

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
  const shownByMount = useExtensionPanelShown()
  // A page kept mounted behind another (the extension page's keep-alive)
  // is told so by its mount point; any other page is on screen.
  const onScreen = shownByMount ?? (placement === "page" || tabActive)
  const actions = usePanelActions({
    store,
    panelKey: view.key,
    instance: extension.instance,
    context,
    spec: status.spec,
    // While the window's place is not known (`null`), nothing acts: what
    // the panel shows is the place before.
    onScreen: onScreen && context !== null,
  })
  const panelKey = view.key
  const actionsRef = useRef(actions)
  // A layout effect: every layout effect runs before any passive one, so a
  // child's `watch` never acts on the panel as it was a render ago.
  useLayoutEffect(() => {
    actionsRef.current = actions
  })
  const isRunning = useCallback(
    (name: string, params: Params) =>
      actionsRef.current.isRunning(name, params),
    []
  )
  const handlers = useMemo(() => {
    const entries = HOST_ACTION_NAMES.map(
      (name): [string, (params: Params) => Promise<void>] => [
        name,
        (params: Params) => actionsRef.current.run(name, params ?? {}),
      ]
    )
    // `codeg.launchPanel` bound to anything but a press.
    entries.push([LAUNCH_PANEL_UNPRESSED, () => refuseUnpressed(panelKey)])
    return Object.fromEntries(entries)
  }, [panelKey])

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
              <PanelContextSync
                store={store}
                context={context}
                onScreen={onScreen}
              />
              <PanelConfirmation
                isRunning={isRunning}
                place={placeKey(context, onScreen)}
              />
            </ActionProvider>
          </ValidationProvider>
        </VisibilityProvider>
      </StateProvider>
    </div>
  )
}

/**
 * Keeps `/codeg/context` (see the module comment). Drawn after the
 * elements and with them: its layout effect runs once their first render
 * is committed and before their `watch` effects first run, so the first
 * context it gives — a new object each time the elements are drawn anew —
 * is a change those effects see.
 */
function PanelContextSync({
  store,
  context,
  onScreen,
}: {
  store: PanelStore
  context: PanelContext | null
  onScreen: boolean
}) {
  const given = useRef<PanelContext | null>(null)
  useLayoutEffect(() => {
    // `null`: the window's place is not known yet.
    if (!onScreen || context === null) return
    if (given.current !== null && sameContext(given.current, context)) return
    given.current = context
    store.setContext(context)
  }, [store, context, onScreen])
  return null
}

interface PanelActionsInput {
  store: PanelStore
  panelKey: ExtensionPanelRenderProps["view"]["key"]
  instance: ExtensionPanelRenderProps["extension"]["instance"]
  context: PanelContext | null
  /** The spec on screen: the actions running belong to it. */
  spec: Spec | null
  onScreen: boolean
}

interface PanelActions {
  /** Run one of Codeg's actions. Rejects when it did not do what it was
   *  asked (after saying so); never settles when it is not to happen. */
  run: (name: HostActionName, params: Params) => Promise<void>
  /** Whether the same action with the same params is running now. */
  isRunning: (name: string, params: Params) => boolean
}

/** `codeg.launchPanel` from a `watch` or a follow-up: refused. */
function refuseUnpressed(panelKey: string): Promise<void> {
  console.warn(
    "[Extensions] codeg.launchPanel runs only when pressed; refused from",
    panelKey
  )
  return Promise.reject(new PanelActionRefused())
}

/** The window's place as `PanelConfirmation` compares it: the context
 *  (`null`, not known, is a place of its own) and whether the panel is on
 *  screen. */
function placeKey(context: PanelContext | null, onScreen: boolean): string {
  return JSON.stringify([
    onScreen,
    context === null,
    context?.folderId ?? null,
    context?.conversationId ?? null,
  ])
}

/** Whether two contexts are the same place. Not knowing the place
 *  (`null`) is no place, not even the empty one. */
function sameContext(a: PanelContext | null, b: PanelContext | null): boolean {
  if (a === null || b === null) return a === b
  return (
    (a?.folderId ?? null) === (b?.folderId ?? null) &&
    (a?.conversationId ?? null) === (b?.conversationId ?? null)
  )
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** The one place a panel's host action runs. */
function usePanelActions({
  store,
  panelKey,
  instance,
  context,
  spec,
  onScreen,
}: PanelActionsInput): PanelActions {
  const t = useTranslations("extensions.U5")
  const route = useOptionalWorkbenchRoute()
  // The width-free part: a panel does not re-render on each drag step.
  const aux = useOptionalAuxPanelTabs()
  // The actions running now, by what they were asked: the same one again
  // (a second click, the same selection) waits for nothing. One set per
  // spec: a new spec's actions are its own, whatever an old one still waits
  // for.
  const inFlight = useRef({ spec, keys: new Set<string>() })
  useLayoutEffect(() => {
    if (inFlight.current.spec !== spec) {
      inFlight.current = { spec, keys: new Set<string>() }
    }
  }, [spec])
  // The window's context as it is now, for a request that comes back later.
  const contextRef = useRef(context)
  useLayoutEffect(() => {
    contextRef.current = context
  })

  const invalid = () => new PanelActionError(t("action.invalid"))
  const needRoute = () => {
    if (!route) throw new PanelActionError(t("action.unavailable"))
    return route
  }

  const request = async (params: Params) => {
    const name = typeof params.name === "string" ? params.name.trim() : ""
    if (!name) throw invalid()
    const { resultPath } = params
    if (resultPath !== undefined && typeof resultPath !== "string") {
      throw invalid()
    }
    const sentSpec = store.getStatus().spec
    const sentLoads = store.stateLoads()
    // The answer — and whatever the binding does after it, `onSuccess` or
    // `onError` — belongs to the folder and conversation it was asked for:
    // after either changed, all of it is dropped, a failure too. After only
    // the spec changed (a process posting it again, e.g. in another
    // language, which keeps the panel's state), a successful answer still
    // goes into the state at `resultPath`; what the old spec's binding would
    // do after it, or after a failure, is dropped. A post that also brought
    // a state counts as a change of more than the spec: the answer is
    // dropped, so it never overwrites that newer state.
    const contextMoved = () => !sameContext(contextRef.current, context)
    const specMoved = () => store.getStatus().spec !== sentSpec
    let outcome: Awaited<ReturnType<typeof panelRequest>>
    try {
      outcome = await panelRequest({
        key: panelKey,
        name,
        input: params.input,
        context,
      })
    } catch (error) {
      if (contextMoved() || specMoved()) throw new PanelActionDiscarded()
      throw error
    }
    if (contextMoved() || (specMoved() && store.stateLoads() !== sentLoads)) {
      throw new PanelActionDiscarded()
    }
    const moved = specMoved()
    let value: unknown
    try {
      value = unwrapCallOutcome(outcome)
    } catch (error) {
      if (moved) throw new PanelActionDiscarded()
      throw error
    }
    if (resultPath !== undefined) {
      // Through the store: the same path guard and budget as any write. The
      // pointer `""` is the whole state. A refused write has shown its
      // notice; the binding goes on as a failure.
      const taken =
        resultPath === ""
          ? isRecord(value) && store.replace(value)
          : store.trySet(resultPath, value === undefined ? null : value)
      if (!taken && !moved) {
        if (resultPath === "" && !isRecord(value)) throw invalid()
        throw new PanelActionRefused()
      }
    }
    if (moved) throw new PanelActionDiscarded()
  }

  const openConversation = async (params: Params) => {
    const id = idParam(params.conversationId)
    if (id === null) throw invalid()
    await openConversationById(needRoute(), id)
  }

  const openFolder = async (params: Params) => {
    const id = idParam(params.folderId)
    if (id === null) throw invalid()
    await openFolderById(needRoute(), id)
  }

  const openTask = async (params: Params) => {
    const id = idParam(params.taskId)
    if (id === null) throw invalid()
    // The board opens on the task's project, with the task's detail open.
    await openTaskById(needRoute(), id)
  }

  // Only this extension's own panels; only from a press
  // (`LAUNCH_PANEL_UNPRESSED` otherwise).
  const launchPanel = (params: Params) => {
    const panel = typeof params.panel === "string" ? params.panel.trim() : ""
    if (!panel) throw invalid()
    const { placement } = params
    if (
      isGiven(placement) &&
      placement !== "workspace" &&
      placement !== "page"
    ) {
      throw invalid()
    }
    const refusal = launchExtensionPanel(
      instance,
      {
        panel,
        placement:
          placement === "workspace" || placement === "page"
            ? placement
            : undefined,
        launch: params.launch,
      },
      { route, aux }
    )
    if (refusal === "tooLarge") {
      throw new PanelActionError(t("action.launchTooLarge"))
    }
    if (refusal !== null) throw new PanelActionError(t("action.launchFailed"))
  }

  const draftMessage = (params: Params) => {
    const text = textParam(params.text)
    if (text === null) throw invalid()
    let target: ComposerDraftTarget = { kind: "active" }
    if (isGiven(params.conversationId)) {
      const id = idParam(params.conversationId)
      if (id === null) throw invalid()
      target = { kind: "conversation", conversationId: id }
    }
    if (!requestComposerDraft(target, text, instance)) {
      throw new PanelActionError(t("action.noComposer"), "info")
    }
  }

  // Synchronous up to the open: in a browser `window.open` must run inside
  // the click.
  const openUrl = (params: Params) => {
    const target = urlTarget(params.url)
    if (target === null) {
      throw new PanelActionError(t("action.unsupportedUrl"))
    }
    return target.kind === "browser"
      ? openInSystemBrowser(target.url)
      : openWithOsHandler(target.url)
  }

  const copy = async (params: Params) => {
    const text = textParam(params.text)
    if (text === null) throw invalid()
    if (!(await copyTextToClipboard(text))) {
      throw new PanelActionError(t("action.copyFailed"))
    }
    toast.success(t("action.copied"))
  }

  const report = (error: unknown) => {
    if (error instanceof PanelActionRefused) return
    if (error instanceof PanelActionError) {
      if (error.tone === "info") toast.info(error.message)
      else toast.error(error.message)
      return
    }
    console.error("[Extensions] panel action failed:", error)
    toast.error(t("action.failed"), { description: toErrorMessage(error) })
  }

  const run = async (name: HostActionName, params: Params): Promise<void> => {
    // A hidden tab stays mounted; no click comes from there.
    if (!onScreen) return discarded()
    const key = actionKey(name, params, context)
    // The set of the spec this runs for, kept: it is the one to clear.
    const running = inFlight.current.keys
    if (running.has(key)) return discarded()
    running.add(key)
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
        case HOST_ACTION.launchPanel:
          return launchPanel(params)
      }
    } catch (error) {
      if (error instanceof PanelActionDiscarded) return discarded()
      report(error)
      // json-render runs the binding's `onError`, or passes it on to the
      // event, which ends it quietly (`settle`).
      throw error
    } finally {
      running.delete(key)
    }
  }

  const isRunning = (name: string, params: Params): boolean =>
    inFlight.current.keys.has(actionKey(name, params, context))

  return { run, isRunning }
}

function ProblemNote({ problem }: { problem: PanelProblem }) {
  const t = useTranslations("extensions.U5")
  let reason = t("problem.invalid")
  switch (problem.kind) {
    case "invalid":
      if (problem.element !== null) {
        reason = t("problem.invalidElement", { element: problem.element })
      }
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
 *  Codeg draws one: the library's own dialog has no theme. The library asks
 *  before it calls the action, so a second press of one still running would
 *  ask again: that confirmation is never shown and never answered — like
 *  any duplicate, it is left to wait for nothing, so neither its binding's
 *  follow-ups nor (when it came from a parent's `onSuccess`) the parent's
 *  `onError` run. A later confirmation replaces it.
 *
 *  The action's params were read when it was pressed: once the window's
 *  place changes (or the panel leaves the screen) the confirmation shown is
 *  put away the same way — closed, never answered, so it runs for no place
 *  and neither its follow-ups nor a parent's `onError` run. Only the user's
 *  own Cancel cancels. */
function PanelConfirmation({
  isRunning,
  place,
}: {
  isRunning: (name: string, params: Params) => boolean
  /** The window's place and whether the panel is on screen
   *  (`placeKey`). */
  place: string
}) {
  const t = useTranslations("extensions.U5")
  const { pendingConfirmation, confirm, cancel } = useActions()
  const [shelved, setShelved] = useState<PendingConfirmation | null>(null)
  const duplicate =
    pendingConfirmation != null &&
    isRunning(
      pendingConfirmation.action.action,
      pendingConfirmation.action.params
    )
  // Remembered during render (React's "storing information from previous
  // renders"): the duplicate is shelved before anything is committed, so it is
  // never drawn, not even for one frame.
  if (duplicate && pendingConfirmation !== shelved) {
    setShelved(pendingConfirmation)
  }
  const shown =
    pendingConfirmation != null && !duplicate && pendingConfirmation !== shelved
  const asked = shown ? pendingConfirmation?.action.confirm : undefined
  // The place moved on with a confirmation shown: shelved, as a duplicate
  // is (during render, so it is never drawn for the new place).
  const [askedAt, setAskedAt] = useState(place)
  if (askedAt !== place) {
    setAskedAt(place)
    if (shown) setShelved(pendingConfirmation)
  }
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
