"use client"

import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from "react"
import { createPortal } from "react-dom"
import { useTranslations } from "next-intl"
import {
  ArrowUpRight,
  ChevronLeft,
  PanelBottomClose,
  PanelRightClose,
  Unlink,
} from "lucide-react"
import { AgentIcon } from "@/components/agent-icon"
import {
  CanvasConversationSurface,
  draftRuntimeConversationId,
} from "@/components/canvas/canvas-conversation-surface"
import { ConversationStatusDot } from "@/components/conversations/conversation-status-dot"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { OverlayPortalContainerProvider } from "@/components/ui/overlay-portal-container"
import {
  useAcpActions,
  useConnectionStore,
} from "@/contexts/acp-connections-context"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useTabActions, useTabStore } from "@/contexts/tab-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useLinkedConversations } from "@/hooks/use-ask-conversations"
import { useIsMobile } from "@/hooks/use-mobile"
import { createAskConversation } from "@/lib/api"
import {
  clearAskPanelFocusElement,
  setAskPanelFocusElement,
} from "@/lib/ask-panel-focus"
import { formatConversationTitle } from "@/lib/conversation-title"
import { moveMessageInputDraft } from "@/lib/message-input-draft"
import { subscribe } from "@/lib/platform"
import {
  CONVERSATION_CHANGED_EVENT,
  type AgentType,
  type ConversationChange,
  type ConversationStatus,
} from "@/lib/types"
import { cn } from "@/lib/utils"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  claimRuntimeSession,
  releaseRuntimeSession,
} from "@/stores/conversation-runtime-store"
import {
  savedAskKey,
  selectedAsk,
  useAskConversationStore,
  type AskTarget,
} from "@/stores/ask-conversation-store"
import {
  AskPanelContext,
  AskSourceContext,
  StackedAskPanel,
} from "./ask-panel-slot"
import { ConvertAskDialog } from "./convert-ask-dialog"

/**
 * The conversation stays mounted above the two responsive layouts. Only
 * its DOM moves between the right-hand island and the narrow window's
 * lower row. Replacing the portal container would remount the editor and
 * disconnect a first send each time the window crossed the breakpoint.
 */
export function AskConversationDock({ children }: { children: ReactNode }) {
  const { isOpen, activeTab, openTab, setOpen, setActiveTab } =
    useAuxPanelContext()
  const { isConversations } = useWorkbenchRoute()
  const parentId = useTabStore(
    (s) =>
      s.tabs.find((tab) => tab.id === s.activeTabId)?.conversationId ?? null
  )
  const hasTarget = useAskConversationStore(
    (s) => selectedAsk(s, parentId) != null
  )
  const reveal = useCallback(() => openTab("ask"), [openTab])
  const visible = isConversations && isOpen && activeTab === "ask"
  const collapse = useCallback(() => setOpen(false), [setOpen])
  const back = useCallback(() => openTab("session_details"), [openTab])

  useEffect(
    () =>
      useAskConversationStore.subscribe((state, previous) => {
        if (!state.reveal || state.reveal === previous.reveal) return
        const tabs = useTabStore.getState()
        const source = tabs.tabs.find(
          (tab) => tab.conversationId === state.reveal?.parentId
        )
        if (!source) return
        if (source.id !== tabs.activeTabId) tabs.switchTab(source.id)
        openTab("ask")
      }),
    [openTab]
  )

  // Deleting the open row or changing to a conversation without a question
  // takes the rail back to details. On narrow screens avoid opening a drawer.
  const narrow = useIsMobile()
  useEffect(() => {
    if (activeTab !== "ask" || hasTarget) return
    if (narrow) collapse()
    setActiveTab("session_details")
  }, [activeTab, hasTarget, narrow, collapse, setActiveTab])

  return (
    <AskPanelHost
      parentId={parentId}
      visible={visible}
      onOpen={reveal}
      onCollapse={collapse}
      onBack={back}
    >
      {children}
    </AskPanelHost>
  )
}

/** The touch UI owns its Files sheet separately, so an ask opens in
 * the conversation's lower row even when the sheet goes away. */
export function PhoneAskDock({
  parentId,
  onReveal,
  children,
}: {
  parentId: number | null
  onReveal: () => void
  children: ReactNode
}) {
  const [open, setOpen] = useState(false)
  const show = useCallback(() => {
    onReveal()
    setOpen(true)
  }, [onReveal])
  const collapse = useCallback(() => setOpen(false), [])
  useEffect(
    () =>
      useAskConversationStore.subscribe((state, previous) => {
        if (
          state.reveal &&
          state.reveal !== previous.reveal &&
          state.reveal.parentId === parentId
        )
          show()
      }),
    [parentId, show]
  )
  return (
    <AskPanelHost
      parentId={parentId}
      visible={open && parentId != null}
      onOpen={show}
      onCollapse={collapse}
    >
      <StackedAskPanel open={open}>{children}</StackedAskPanel>
    </AskPanelHost>
  )
}

const AskPanelHost = memo(function AskPanelHost({
  parentId,
  visible,
  onOpen,
  onCollapse,
  onBack,
  children,
}: {
  parentId: number | null
  visible: boolean
  onOpen: () => void
  onCollapse: () => void
  onBack?: () => void
  children: ReactNode
}) {
  const hasTargets = useAskConversationStore(
    (s) => Object.keys(s.targets).length > 0
  )
  const kind = useAskConversationStore((s) => selectedAsk(s, parentId)?.kind)
  const [container] = useState(() => {
    if (typeof document === "undefined") return null
    const node = document.createElement("div")
    node.className = "h-full min-h-0 min-w-0 select-text"
    return node
  })
  const slot = useMemo(
    () =>
      container && kind
        ? {
            container,
            kind,
            parentId,
            visible,
            toggle: visible ? onCollapse : onOpen,
          }
        : null,
    [container, kind, parentId, visible, onCollapse, onOpen]
  )
  return (
    <AskPanelContext.Provider value={slot}>
      {children}
      {container &&
        hasTargets &&
        createPortal(
          <AskSurfaces
            parentId={parentId}
            visible={visible}
            onCollapse={onCollapse}
            onBack={onBack}
          />,
          container
        )}
    </AskPanelContext.Provider>
  )
})

function AskSurfaces({
  parentId,
  visible,
  onCollapse,
  onBack,
}: {
  parentId: number | null
  visible: boolean
  onCollapse: () => void
  onBack?: () => void
}) {
  const targets = useAskConversationStore((s) => s.targets)
  const selected = useAskConversationStore((s) => s.selected)
  const key = visible && parentId != null ? selected[parentId] : undefined
  const remembered = useMemo(() => new Set(Object.values(selected)), [selected])

  useEffect(
    () =>
      useTabStore.subscribe((next, prev) => {
        if (next.rawTabs === prev.rawTabs) return
        const open = new Set(next.rawTabs.map((tab) => tab.conversationId))
        useAskConversationStore.getState().retainSources(open)
      }),
    []
  )

  useEffect(() => {
    let disposed = false
    let unlisten: (() => void) | undefined
    void subscribe<ConversationChange>(CONVERSATION_CHANGED_EVENT, (change) => {
      if (change.kind === "deleted") {
        useAskConversationStore.getState().removeConversation(change.id)
      }
    }).then((off) => {
      if (disposed) off()
      else unlisten = off
    })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [])

  return (
    <AskSourceContext.Provider value={parentId ?? undefined}>
      {Object.values(targets).map((item) => (
        <AskSurface
          key={item.contextKey}
          target={item}
          visible={item.contextKey === key}
          remembered={remembered.has(item.contextKey)}
          onCollapse={onCollapse}
          onBack={onBack}
        />
      ))}
    </AskSourceContext.Provider>
  )
}

function AskSurface({
  target,
  visible,
  remembered,
  onCollapse,
  onBack,
}: {
  target: AskTarget
  visible: boolean
  remembered: boolean
  onCollapse: () => void
  onBack?: () => void
}) {
  const {
    contextKey,
    conversationId,
    parentConversationId,
    agentType,
    folderId,
    workingDir,
  } = target
  const { registerLiveSurfaceKeys, setActiveKey } = useAcpActions()
  const connections = useConnectionStore()
  // Only the change to/from prompting matters here. Subscribing to the
  // entire connection would re-render the panel header on every token.
  const prompting = useSyncExternalStore(
    useCallback(
      (notify) => connections.subscribeKey(contextKey, notify),
      [connections, contextKey]
    ),
    () => connections.getConnection(contextKey)?.status === "prompting",
    () => false
  )
  const busy = target.initialSend != null || target.creating || prompting
  const keepLive = visible || busy
  useEffect(() => {
    if (!keepLive) return
    const source = `ask-panel:${contextKey}`
    registerLiveSurfaceKeys(source, new Set([contextKey]))
    return () => registerLiveSurfaceKeys(source, new Set())
  }, [contextKey, keepLive, registerLiveSurfaceKeys])
  useEffect(() => {
    if (!visible) return
    return () => {
      clearAskPanelFocusElement()
      if (connections.getActiveKey() === contextKey) {
        setActiveKey(useTabStore.getState().activeTabId)
      }
    }
  }, [visible, connections, contextKey, setActiveKey])
  useEffect(() => {
    if (!remembered && !busy)
      useAskConversationStore.getState().prune(contextKey)
  }, [remembered, busy, contextKey])
  // Fixed at mount: the surface pins its runtime session to the id it mounted
  // with (a new ask streams under a draft id), and the row its first send
  // creates must not re-key it. Same for the first message, which the surface
  // reads once.
  const [mountConversationId] = useState(conversationId)
  const [runtimeId] = useState(
    () => conversationId ?? draftRuntimeConversationId(contextKey)
  )
  const [initialSend] = useState(target.initialSend)
  const [section, setSection] = useState<HTMLElement | null>(null)

  // A question can also be open in a normal tab. Either view can be closed
  // first without taking the shared transcript away from the other.
  useEffect(() => {
    claimRuntimeSession(runtimeId)
    return () => {
      const inTab = useTabStore
        .getState()
        .tabs.some(
          (tab) =>
            (tab.runtimeConversationId ?? tab.conversationId) === runtimeId
        )
      if (!inTab) releaseRuntimeSession(runtimeId)
    }
  }, [runtimeId])

  // Keep streaming under the original key. Only the editor's storage follows
  // the new row, so a follow-up typed before or after that row arrived can be
  // restored from the list with the rest of this conversation.
  const draftStorageKey = `canvas-draft:${
    conversationId == null ? contextKey : savedAskKey(conversationId)
  }`
  useEffect(() => {
    if (mountConversationId == null && conversationId != null) {
      moveMessageInputDraft(`canvas-draft:${contextKey}`, draftStorageKey)
    }
  }, [contextKey, conversationId, draftStorageKey, mountConversationId])

  // The ask runs in its folder (a new one in the main conversation's, which is
  // where the backend creates it); `draftTarget` is also how the surface finds
  // that folder for a row the workspace list doesn't carry.
  const draftTarget = useMemo(
    () => ({
      kind: "folder" as const,
      folderId,
      workingDir: workingDir ?? "",
    }),
    [folderId, workingDir]
  )
  // An ask shows its own folder and can't be moved — the same rule a bound
  // tab follows.
  const folderPickerOverride = useMemo(
    () => ({
      folderId,
      editable: false,
      onSelectFolder: () => {},
      onSelectChatMode: () => {},
    }),
    [folderId]
  )
  const createDraftConversation = useCallback(
    // Filed in the folder this surface's agent is running in, whatever the
    // main conversation has done since. The row may land under another
    // conversation than the one passed (asked from an ask, it goes under
    // that ask's main conversation): the panel follows it there, so its
    // header finds the row in the right ask list.
    async (agent: AgentType, seed: string | undefined) => {
      const created = await createAskConversation(
        parentConversationId,
        folderId,
        agent,
        seed
      )
      useAskConversationStore
        .getState()
        .setCreated(
          contextKey,
          created.conversationId,
          created.parentConversationId,
          runtimeId
        )
      return created
    },
    [contextKey, parentConversationId, folderId, runtimeId]
  )
  const handleInitialSendConsumed = useCallback(
    () => useAskConversationStore.getState().consumeInitialSend(contextKey),
    [contextKey]
  )
  const handleCreatingChange = useCallback(
    (creating: boolean) =>
      useAskConversationStore.getState().setCreating(contextKey, creating),
    [contextKey]
  )
  if (!remembered && !busy) return null
  return (
    <section
      ref={setSection}
      data-ask-panel=""
      className={cn(
        "flex h-full min-h-0 min-w-0 flex-col",
        !visible && "hidden"
      )}
      inert={!visible}
      onFocusCapture={(event) => setAskPanelFocusElement(event.target)}
      onBlurCapture={(event) => clearAskPanelFocusElement(event.target)}
    >
      {visible && (
        <AskHeader target={target} onBack={onBack} onCollapse={onCollapse} />
      )}
      {/* Keep the editor mounted like the main conversation tabs. Its
          popovers travel with it when the panel moves or is detached. */}
      <OverlayHostHiddenProvider hidden={!visible}>
        <OverlayPortalContainerProvider container={section}>
          <CanvasConversationSurface
            contextKey={contextKey}
            draftStorageKey={draftStorageKey}
            conversationId={mountConversationId}
            agentType={agentType}
            draftTarget={draftTarget}
            createDraftConversation={createDraftConversation}
            initialSend={initialSend}
            onInitialSendConsumed={handleInitialSendConsumed}
            onCreatingChange={handleCreatingChange}
            folderPickerOverride={folderPickerOverride}
            checksOpenInPanel
            isActive={visible}
            connectInBackground={target.initialSend != null}
            className="min-h-0 min-w-0 flex-1"
          />
        </OverlayPortalContainerProvider>
      </OverlayHostHiddenProvider>
    </section>
  )
}

const ACTION =
  "inline-flex size-7 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-foreground/10 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50"

function AskHeader({
  target,
  onBack,
  onCollapse,
}: {
  target: AskTarget
  onBack?: () => void
  onCollapse: () => void
}) {
  const t = useTranslations("Folder.askConversations")
  const tCheck = useTranslations("Folder.checkConversations")
  const tDetails = useTranslations("Folder.sessionDetails")
  const { conversationId, parentConversationId, kind, agentType, folderId } =
    target
  const { openTab } = useTabActions()
  const mobileUi = useMobileUi()
  const rows = useLinkedConversations(parentConversationId, kind)
  const listed = rows?.find((row) => row.id === conversationId)
  const unlinked = useAppWorkspaceStore((s) =>
    s.conversations.find((row) => row.id === conversationId)
  )
  const summary = listed ?? unlinked
  const status = summary?.status as ConversationStatus | undefined
  const title =
    formatConversationTitle(summary?.title ?? "") ||
    (kind === "check" ? tCheck("untitled") : t("untitled"))
  const [confirm, setConfirm] = useState(false)
  return (
    <div className="flex h-10 min-w-0 shrink-0 items-center gap-1 border-b border-border/50 px-2">
      {onBack && (
        <button
          type="button"
          className={ACTION}
          title={tDetails("menuLabel")}
          aria-label={tDetails("menuLabel")}
          onClick={onBack}
        >
          <ChevronLeft className="size-4 rtl:rotate-180" />
        </button>
      )}
      <div className="flex min-w-0 flex-1 items-center gap-1.5">
        <AgentIcon agentType={agentType} className="size-4 shrink-0" />
        {status && (
          <ConversationStatusDot
            status={status}
            size="sm"
            className={
              status === "in_progress" ? "motion-safe:animate-pulse" : undefined
            }
          />
        )}
        <h2
          className="min-w-0 truncate text-sm text-foreground/90"
          title={title}
        >
          {title}
        </h2>
      </div>
      {conversationId != null && !mobileUi && (
        <button
          type="button"
          className={ACTION}
          title={t("openInTab")}
          aria-label={t("openInTab")}
          onClick={() => {
            onCollapse()
            openTab(
              folderId,
              conversationId,
              agentType,
              true,
              summary?.title ?? undefined
            )
          }}
        >
          <ArrowUpRight className="size-4" />
        </button>
      )}
      {listed && (
        <>
          <button
            type="button"
            className={ACTION}
            title={t("convertToRegular")}
            aria-label={t("convertToRegular")}
            onClick={() => setConfirm(true)}
          >
            <Unlink className="size-4" />
          </button>
          <ConvertAskDialog
            target={{ id: listed.id, title }}
            open={confirm}
            onOpenChange={setConfirm}
          />
        </>
      )}
      <button
        type="button"
        className={ACTION}
        title={t("collapse")}
        aria-label={t("collapse")}
        onClick={onCollapse}
      >
        <PanelRightClose className="size-4 [.stacked-ask_&]:hidden" />
        <PanelBottomClose className="hidden size-4 [.stacked-ask_&]:block" />
      </button>
    </div>
  )
}
