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
import { ArrowLeft, ArrowUpRight, PanelBottomClose, Unlink } from "lucide-react"
import { AgentIcon } from "@/components/agent-icon"
import {
  CanvasConversationSurface,
  draftRuntimeConversationId,
} from "@/components/canvas/canvas-conversation-surface"
import { ConversationStatusDot } from "@/components/conversations/conversation-status-dot"
import { GIT_TOOLBAR_ICON_BUTTON_CLASS } from "@/components/layout/git-toolbar-controls"
import {
  DelegationIdentityAvatar,
  DelegationIdentityName,
} from "@/components/message/delegation-identity"
import { useCollabSession } from "@/components/message/use-collab-session"
import { LiveTranscriptView } from "@/components/message/live-transcript-view"
import { Button } from "@/components/ui/button"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { OverlayPortalContainerProvider } from "@/components/ui/overlay-portal-container"
import {
  useAcpActions,
  useConnectionStore,
} from "@/contexts/acp-connections-context"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useTabStore } from "@/contexts/tab-context"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { useOptionalWorkspaceActions } from "@/contexts/workspace-context"
import { useLinkedConversations } from "@/hooks/use-ask-conversations"
import {
  useDelegationCardModel,
  type DelegationCardSource,
  type DelegationIdentity,
} from "@/hooks/use-delegation-card-model"
import { useCollabSelect } from "@/hooks/use-collab-tree"
import { useOpenAgentTab } from "@/hooks/use-open-agent-tab"
import { collabAgent } from "@/lib/collab"
import { useIsMobile } from "@/hooks/use-mobile"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { createAskConversation } from "@/lib/api"
import {
  clearAskPanelFocusElement,
  setAskPanelFocusElement,
} from "@/lib/ask-panel-focus"
import { conversationOutcome } from "@/lib/conversation-outcome"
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
  OpenNavSubAgentContext,
  type NavSubAgent,
} from "./ask-panel-slot"
import { ConvertAskDialog } from "./convert-ask-dialog"

// Viewing an agent is temporary. Keep the selected ask (and any draft
// or pending first send) intact, and never carry a child to another parent.
type ShownAgent = { parentId: number; agent: NavSubAgent }

function usePanelDetail(parentId: number | null, onReveal: () => void) {
  const [detail, setDetail] = useState<"linked" | ShownAgent | null>(null)
  const activate = useOptionalWorkspaceActions()?.activateConversationPane
  const hasLinked = useAskConversationStore(
    (s) => selectedAsk(s, parentId) != null
  )
  const openLinked = useCallback(() => {
    onReveal()
    setDetail("linked")
  }, [onReveal])
  const openAgent = useCallback(
    (agent: NavSubAgent) => {
      if (parentId == null) return
      // Reveal the parent too if a maximized file had hidden it.
      activate?.()
      onReveal()
      setDetail({ parentId, agent })
    },
    [parentId, activate, onReveal]
  )
  const back = useCallback(() => setDetail(null), [])
  const shownAgent = detail === "linked" ? null : detail
  return {
    reading: detail != null,
    hasTarget: shownAgent ? shownAgent.parentId === parentId : hasLinked,
    shownAgent,
    openAgent: parentId == null ? null : openAgent,
    openLinked,
    back,
  }
}

/**
 * The conversation stays mounted above the two responsive layouts. Only
 * its DOM moves between the right-hand island and the narrow window's
 * lower row. Replacing the portal container would remount the editor and
 * disconnect a first send each time the window crossed the breakpoint.
 */
export function AskConversationDock({ children }: { children: ReactNode }) {
  const { isOpen, activeTab, openTab, setOpen } = useAuxPanelContext()
  const { isConversations } = useWorkbenchRoute()
  const parentId = useTabStore(
    (s) =>
      s.tabs.find((tab) => tab.id === s.activeTabId)?.conversationId ?? null
  )
  const reveal = useCallback(() => openTab("session_details"), [openTab])
  const { reading, hasTarget, shownAgent, openAgent, openLinked, back } =
    usePanelDetail(parentId, reveal)
  const narrow = useIsMobile()
  const inDetails = isOpen && activeTab === "session_details"
  if (reading && (!inDetails || (!hasTarget && !narrow))) back()
  const visible = isConversations && inDetails && reading
  const collapse = useCallback(() => setOpen(false), [setOpen])

  useEffect(
    () =>
      useAskConversationStore.subscribe((state, previous) => {
        if (!state.reveal || state.reveal === previous.reveal) return
        const tabs = useTabStore.getState()
        const source = tabs.tabs.find(
          (tab) => tab.conversationId === state.reveal?.parentId
        )
        // A search result can open a question whose parent has no tab
        // yet. The search opens that tab in the same event, once admitted.
        if (source && source.id !== tabs.activeTabId) tabs.switchTab(source.id)
        openLinked()
      }),
    [openLinked]
  )

  // When the selected detail disappears in a narrow window, close the
  // panel before returning to details so the drawer never covers the page.
  useEffect(() => {
    if (narrow && reading && !hasTarget) collapse()
  }, [narrow, reading, hasTarget, collapse])

  return (
    <AskPanelHost
      parentId={parentId}
      visible={visible}
      shownAgent={shownAgent}
      openAgent={openAgent}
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
  const { reading, hasTarget, shownAgent, openAgent, openLinked, back } =
    usePanelDetail(parentId, onReveal)
  if (reading && !hasTarget) back()
  useEffect(
    () =>
      useAskConversationStore.subscribe((state, previous) => {
        if (
          state.reveal &&
          state.reveal !== previous.reveal &&
          state.reveal.parentId === parentId
        )
          openLinked()
      }),
    [parentId, openLinked]
  )
  return (
    <AskPanelHost
      parentId={parentId}
      visible={reading && hasTarget}
      shownAgent={shownAgent}
      openAgent={openAgent}
      onCollapse={back}
    >
      {children}
    </AskPanelHost>
  )
}

const AskPanelHost = memo(function AskPanelHost({
  parentId,
  visible,
  shownAgent,
  openAgent,
  onCollapse,
  onBack,
  children,
}: {
  parentId: number | null
  visible: boolean
  shownAgent: ShownAgent | null
  openAgent: ((agent: NavSubAgent) => void) | null
  onCollapse: () => void
  onBack?: () => void
  children: ReactNode
}) {
  const hasTargets = useAskConversationStore(
    (s) => Object.keys(s.targets).length > 0
  )
  const [container] = useState(() => {
    if (typeof document === "undefined") return null
    const node = document.createElement("div")
    node.className = "h-full min-h-0 min-w-0 select-text"
    return node
  })
  const slot = useMemo(
    () => (visible && container ? { container, onBack } : null),
    [container, visible, onBack]
  )
  return (
    <AskPanelContext.Provider value={slot}>
      <OpenNavSubAgentContext.Provider value={openAgent}>
        {children}
      </OpenNavSubAgentContext.Provider>
      {container &&
        visible &&
        shownAgent?.parentId === parentId &&
        createPortal(
          shownAgent.agent.kind === "collab" ? (
            <CollabPanel
              conversationId={shownAgent.agent.conversationId}
              onCollapse={onCollapse}
              onBack={onBack}
            />
          ) : (
            <DelegationPanel
              source={shownAgent.agent.source}
              onCollapse={onCollapse}
              onBack={onBack}
            />
          ),
          container
        )}
      {container &&
        hasTargets &&
        createPortal(
          <AskSurfaces
            parentId={parentId}
            visible={visible && !shownAgent}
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
    async (
      agent: AgentType,
      seed: string | undefined,
      agentInstance?: AgentInstanceId
    ) => {
      const created = await createAskConversation(
        parentConversationId,
        folderId,
        agent,
        seed,
        agentInstance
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
    <PanelSurface
      visible={visible}
      header={<AskTitle target={target} />}
      onBack={onBack}
      onCollapse={onCollapse}
    >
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
        takesJumps={visible}
        isActive={visible}
        connectInBackground={target.initialSend != null}
        className="min-h-0 min-w-0 flex-1"
      />
    </PanelSurface>
  )
}

// Resolved above the list: the row can unmount and the agent's connection can
// change while its transcript is being read.
function CollabPanel({
  conversationId,
  ...actions
}: {
  conversationId: number
  onBack?: () => void
  onCollapse: () => void
}) {
  const agent = useCollabSelect(conversationId, (tree) =>
    collabAgent(tree, conversationId)
  )
  const { identity, title } = useCollabSession(agent, {
    sessionId: conversationId,
  })
  const openTab = useOpenAgentTab()
  return (
    <AgentPanel
      conversationId={conversationId}
      connectionId={agent?.connection_id ?? null}
      identity={identity}
      title={title}
      onOpenTab={
        agent && !agent.deleted ? () => openTab(conversationId) : undefined
      }
      {...actions}
    />
  )
}

function DelegationPanel({
  source,
  onBack,
  onCollapse,
}: {
  source: DelegationCardSource
  onBack?: () => void
  onCollapse: () => void
}) {
  const { identity, childConversationId } = useDelegationCardModel(source)

  useEffect(() => {
    if (childConversationId == null) onCollapse()
  }, [childConversationId, onCollapse])
  if (childConversationId == null) return null

  return (
    <AgentPanel
      conversationId={childConversationId}
      connectionId={null}
      identity={identity}
      onBack={onBack}
      onCollapse={onCollapse}
    />
  )
}

function AgentPanel({
  conversationId,
  connectionId,
  identity,
  title,
  onOpenTab,
  onBack,
  onCollapse,
}: {
  conversationId: number
  connectionId: string | null
  identity: DelegationIdentity
  /** What its conversation is called. */
  title?: string
  /** Opens it as a tab, where the user can write to it. */
  onOpenTab?: () => void
  onBack?: () => void
  onCollapse: () => void
}) {
  const t = useTranslations("Folder.chat.delegation")
  const tOpen = useTranslations("PersonalAgent.timeline")
  return (
    <PanelSurface
      visible
      label={t("detailTitle")}
      header={
        <>
          <h2 className="flex min-w-0 flex-1 items-center gap-1.5 pe-1">
            <DelegationIdentityAvatar identity={identity} size="overlay" />
            {title ? (
              <span className="min-w-0 truncate text-sm text-foreground/90">
                {title}
              </span>
            ) : (
              <DelegationIdentityName
                identity={identity}
                className="min-w-0 truncate text-sm text-foreground/90"
              />
            )}
          </h2>
          {onOpenTab ? (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className={GIT_TOOLBAR_ICON_BUTTON_CLASS}
              title={tOpen("openConversation")}
              aria-label={tOpen("openConversation")}
              onClick={onOpenTab}
            >
              <ArrowUpRight className="size-3.5 rtl:-scale-x-100" aria-hidden />
            </Button>
          ) : null}
        </>
      }
      onBack={onBack}
      onCollapse={onCollapse}
    >
      <LiveTranscriptView
        key={conversationId}
        conversationId={conversationId}
        connectionId={connectionId}
        agentType={identity.agentType}
      />
    </PanelSurface>
  )
}

function PanelSurface({
  visible,
  label,
  header,
  onBack,
  onCollapse,
  children,
}: {
  visible: boolean
  label?: string
  header: ReactNode
  onBack?: () => void
  onCollapse: () => void
  children: ReactNode
}) {
  const t = useTranslations("Folder.askConversations")
  const tDetails = useTranslations("Folder.sessionDetails")
  const [section, setSection] = useState<HTMLElement | null>(null)
  useEffect(() => {
    if (visible) return () => clearAskPanelFocusElement()
  }, [visible])
  return (
    <section
      ref={setSection}
      data-ask-panel=""
      aria-label={label}
      className={cn(
        "flex h-full min-h-0 min-w-0 flex-col",
        !visible && "hidden"
      )}
      inert={!visible}
      onFocusCapture={(event) => setAskPanelFocusElement(event.target)}
      onBlurCapture={(event) => clearAskPanelFocusElement(event.target)}
    >
      {visible && (
        // The band every aux tab opens with, and its round ghost buttons.
        <div
          className={cn(
            "flex h-10 min-w-0 shrink-0 items-center gap-1 border-b border-border/50 pe-1",
            onBack ? "ps-1" : "ps-3"
          )}
        >
          {onBack && (
            <Button
              type="button"
              variant="ghost"
              size="icon"
              className={GIT_TOOLBAR_ICON_BUTTON_CLASS}
              title={tDetails("menuLabel")}
              aria-label={tDetails("menuLabel")}
              onClick={onBack}
            >
              <ArrowLeft className="size-3.5 rtl:rotate-180" aria-hidden />
            </Button>
          )}
          {header}
          {/* Only for the row under the conversation, which nothing else
              closes on a phone. In the right column the title bar's toggle
              already does this. */}
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className={cn(
              GIT_TOOLBAR_ICON_BUTTON_CLASS,
              "hidden [.stacked-ask_&]:inline-flex"
            )}
            title={t("collapse")}
            aria-label={t("collapse")}
            onClick={onCollapse}
          >
            <PanelBottomClose className="size-3.5" aria-hidden />
          </Button>
        </div>
      )}
      {/* Keep the editor mounted like the main conversation tabs. Its
          popovers travel with it when the panel moves or is detached. */}
      <OverlayHostHiddenProvider hidden={!visible}>
        <OverlayPortalContainerProvider container={section}>
          {children}
        </OverlayPortalContainerProvider>
      </OverlayHostHiddenProvider>
    </section>
  )
}

function AskTitle({ target }: { target: AskTarget }) {
  const t = useTranslations("Folder.askConversations")
  const tCheck = useTranslations("Folder.checkConversations")
  const { conversationId, parentConversationId, kind, agentType } = target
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
    <>
      <div className="flex min-w-0 flex-1 items-center gap-1.5 pe-1">
        <AgentIcon agentType={agentType} className="size-4 shrink-0" />
        {summary && (
          <ConversationStatusDot
            status={status}
            stopped={conversationOutcome(summary) === "stopped"}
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
      {listed && (
        <>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className={GIT_TOOLBAR_ICON_BUTTON_CLASS}
            title={t("convertToRegular")}
            aria-label={t("convertToRegular")}
            onClick={() => setConfirm(true)}
          >
            <Unlink className="size-3.5" aria-hidden />
          </Button>
          <ConvertAskDialog
            target={{ id: listed.id, title }}
            open={confirm}
            onOpenChange={setConfirm}
          />
        </>
      )}
    </>
  )
}
