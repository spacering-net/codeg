"use client"

import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import {
  ArrowUpRight,
  ChevronDown,
  PanelRightClose,
  Plus,
  Unlink,
} from "lucide-react"
import { AgentIcon } from "@/components/agent-icon"
import { CanvasConversationSurface } from "@/components/canvas/canvas-conversation-surface"
import { ConversationStatusDot } from "@/components/conversations/conversation-status-dot"
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { useAcpActions } from "@/contexts/acp-connections-context"
import { useAuxPanelContext } from "@/contexts/aux-panel-context"
import { useTabActions, useTabStore } from "@/contexts/tab-context"
import {
  useAskConversations,
  useCheckConversations,
  useLinkedConversations,
} from "@/hooks/use-ask-conversations"
import { useConnection } from "@/hooks/use-connection"
import { useWorkbenchRoute } from "@/contexts/workbench-route-context"
import { createAskConversation } from "@/lib/api"
import { formatConversationTitle } from "@/lib/conversation-title"
import {
  clearAskPanelFocusElement,
  setAskPanelFocusElement,
} from "@/lib/menu-close-shortcut"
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
  useAskConversationDrawerStore,
  type AskConversationDrawerTarget,
} from "@/stores/ask-conversation-drawer-store"
import { resolveFolderWorkingDir } from "./resolve-folder-working-dir"
import { useDetachAskConversation } from "./use-detach-ask-conversation"

export function useActiveAskParent() {
  return useTabStore(
    (s) => s.tabs.find((tab) => tab.id === s.activeTabId) ?? null
  )
}

export function useAskPanelIndicator() {
  const parent = useActiveAskParent()
  const asks = useAskConversations(parent?.conversationId ?? null)
  const checks = useCheckConversations(parent?.conversationId ?? null)
  const rows = [...(asks ?? []), ...(checks ?? [])]
  const pending = useAskConversationDrawerStore((s) => {
    const target =
      parent?.conversationId == null
        ? null
        : s.activeByParent[parent.conversationId]
    return (
      target != null &&
      (target.initialSend != null || s.creatingKeys[target.contextKey])
    )
  })
  return pending || rows.some((row) => row.status === "in_progress")
    ? "running"
    : rows.length
      ? "present"
      : undefined
}

/** Mounted once inside AuxPanel. Only remembered or busy ask surfaces survive
 * switching; unrelated auxiliary tabs keep their original teardown contract. */
export function AuxPanelAskTab({ visible }: { visible: boolean }) {
  const t = useTranslations("Folder.askConversations")
  const parent = useActiveAskParent()
  const parentId = parent?.conversationId ?? null
  const { isConversations } = useWorkbenchRoute()
  const shown = visible && isConversations
  const { setOpen } = useAuxPanelContext()
  const { openTab } = useTabActions()
  const targets = useAskConversationDrawerStore((s) => s.targets)
  const target = useAskConversationDrawerStore((s) =>
    parentId == null ? null : (s.activeByParent[parentId] ?? null)
  )
  const asks = useAskConversations(target?.parentConversationId ?? parentId)
  const checks = useCheckConversations(target?.parentConversationId ?? parentId)
  const rows = useMemo(
    () =>
      [...(asks ?? []), ...(checks ?? [])].sort(
        (a, b) => b.created_at.localeCompare(a.created_at) || b.id - a.id
      ),
    [asks, checks]
  )
  const listed = rows.find((row) => row.id === target?.conversationId)
  const unlinked = useAppWorkspaceStore((s) =>
    target?.conversationId != null
      ? (s.conversations.find((row) => row.id === target.conversationId) ??
        null)
      : null
  )
  const selected = listed ?? unlinked ?? null
  const detach = useDetachAskConversation()
  const { setActiveKey, releaseActiveKey } = useAcpActions()
  const ownedAskKeyRef = useRef<string | null>(null)
  const [switcherOpen, setSwitcherOpen] = useState(false)
  const [confirmingUnlink, setConfirmingUnlink] = useState<{
    id: number
    title: string
  } | null>(null)
  const [unlinkConfirmOpen, setUnlinkConfirmOpen] = useState(false)
  const [prevShown, setPrevShown] = useState(shown)
  if (prevShown !== shown) {
    setPrevShown(shown)
    if (!shown) {
      setSwitcherOpen(false)
      setUnlinkConfirmOpen(false)
    }
  }
  const [confirmParentId, setConfirmParentId] = useState(parentId)
  if (confirmParentId !== parentId) {
    setConfirmParentId(parentId)
    setUnlinkConfirmOpen(false)
    setConfirmingUnlink(null)
  }

  useEffect(() => {
    useAskConversationDrawerStore.getState().followParent(parentId)
  }, [parentId])
  useEffect(() => {
    if (shown && target) {
      ownedAskKeyRef.current = target.contextKey
      return
    }
    const ownedKey = ownedAskKeyRef.current
    if (!ownedKey) return
    ownedAskKeyRef.current = null
    if (isConversations) {
      const currentTabId = useTabStore.getState().activeTabId
      if (currentTabId) {
        setActiveKey(currentTabId)
        return
      }
    }
    releaseActiveKey(ownedKey)
  }, [shown, target, isConversations, setActiveKey, releaseActiveKey])
  useEffect(
    () => () => {
      const ownedKey = ownedAskKeyRef.current
      if (!ownedKey) return
      ownedAskKeyRef.current = null
      releaseActiveKey(ownedKey)
    },
    [releaseActiveKey]
  )
  useEffect(() => {
    if (!shown) clearAskPanelFocusElement()
  }, [shown])
  useEffect(() => () => clearAskPanelFocusElement(), [])
  useEffect(() => {
    let disposed = false
    let unlisten: (() => void) | undefined
    void subscribe<ConversationChange>(CONVERSATION_CHANGED_EVENT, (change) => {
      if (change.kind === "deleted") {
        useAskConversationDrawerStore.getState().removeConversation(change.id)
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
  const openRow = (row: NonNullable<typeof asks>[number]) => {
    if (parentId == null) return
    const ownerParentId =
      row.parent_id ?? target?.parentConversationId ?? parentId
    const opened = useAskConversationDrawerStore.getState().openExisting({
      kind: row.kind === "check" ? "check" : "ask",
      parentConversationId: ownerParentId,
      sourceParentId: parentId,
      conversationId: row.id,
      agentType: row.agent_type as AgentType,
      folderId: row.folder_id,
      workingDir: resolveFolderWorkingDir(row.folder_id, parent?.workingDir),
    })
    if (!opened) toast.warning(t("pendingFirstMessage"))
  }
  const switcherLabel = !target
    ? t("title")
    : selected?.title
      ? formatConversationTitle(selected.title)
      : t("untitled")
  return (
    <div
      className="relative flex min-h-0 flex-1 flex-col select-text"
      data-ask-panel
      onFocusCapture={(event) => setAskPanelFocusElement(event.target)}
      onBlurCapture={(event) => clearAskPanelFocusElement(event.target)}
    >
      {shown && (
        <div
          className="flex min-w-0 shrink-0 items-center gap-1 border-b p-2"
          data-ask-toolbar
        >
          <DropdownMenu
            open={shown && switcherOpen}
            onOpenChange={(nextOpen) => {
              if (shown && rows.length > 0) setSwitcherOpen(nextOpen)
              else setSwitcherOpen(false)
            }}
          >
            <DropdownMenuTrigger asChild>
              <button
                type="button"
                disabled={rows.length === 0}
                className="flex min-w-0 flex-1 items-center gap-1 rounded px-1 py-1 text-sm hover:bg-muted disabled:pointer-events-none disabled:opacity-60"
                aria-label={t("switchQuestion")}
              >
                {target && (
                  <AgentIcon
                    agentType={target.agentType}
                    className="size-4 shrink-0"
                  />
                )}
                <span className="truncate">{switcherLabel}</span>
                <ChevronDown className="size-3 shrink-0" />
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start">
              {rows.map((row) => (
                <DropdownMenuItem
                  key={row.id}
                  onSelect={() => openRow(row)}
                  aria-current={row.id === selected?.id ? "true" : undefined}
                  className={row.id === selected?.id ? "bg-accent" : undefined}
                >
                  <AgentIcon
                    agentType={row.agent_type as AgentType}
                    className="size-4"
                  />
                  <ConversationStatusDot
                    status={row.status as ConversationStatus}
                    size="sm"
                  />
                  <span className="max-w-64 truncate">
                    {row.title
                      ? formatConversationTitle(row.title)
                      : t("untitled")}
                  </span>
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
          <button
            type="button"
            className="shrink-0 rounded p-1 hover:bg-muted disabled:opacity-40"
            title={t("newQuestion")}
            aria-label={t("newQuestion")}
            disabled={parentId == null}
            onClick={() => {
              if (!parent || parentId == null) return
              if (
                !useAskConversationDrawerStore.getState().openNew({
                  parentConversationId:
                    target?.parentConversationId ?? parentId,
                  sourceParentId: parentId,
                  agentType: parent.agentType,
                  folderId: parent.folderId,
                  workingDir: resolveFolderWorkingDir(
                    parent.folderId,
                    parent.workingDir
                  ),
                })
              )
                toast.warning(t("pendingFirstMessage"))
            }}
          >
            <Plus className="size-4" />
          </button>
          <button
            type="button"
            className="shrink-0 rounded p-1 hover:bg-muted disabled:opacity-40"
            title={t("openInTab")}
            aria-label={t("openInTab")}
            disabled={target?.conversationId == null}
            onClick={() => {
              if (target?.conversationId != null)
                openTab(
                  target.folderId,
                  target.conversationId,
                  target.agentType,
                  true,
                  selected?.title ?? undefined
                )
            }}
          >
            <ArrowUpRight className="size-4" />
          </button>
          {listed && (
            <button
              type="button"
              className="shrink-0 rounded p-1 hover:bg-muted"
              title={t("convertToRegular")}
              aria-label={t("convertToRegular")}
              onClick={() => {
                const listedTitle = listed.title
                  ? formatConversationTitle(listed.title)
                  : t("untitled")
                setConfirmingUnlink({ id: listed.id, title: listedTitle })
                setUnlinkConfirmOpen(true)
              }}
            >
              <Unlink className="size-4" />
            </button>
          )}
          <button
            type="button"
            className="shrink-0 rounded p-1 hover:bg-muted"
            title={t("collapse")}
            aria-label={t("collapse")}
            onClick={() => setOpen(false)}
          >
            <PanelRightClose className="size-4" />
          </button>
        </div>
      )}
      {shown && !target && (
        <div className="overflow-auto p-3 text-sm text-muted-foreground">
          <p>{parentId == null ? t("persistParentFirst") : t("emptyPanel")}</p>
          {rows.map((row) => (
            <button
              key={row.id}
              type="button"
              className="mt-2 block w-full truncate rounded p-2 text-start hover:bg-muted"
              onClick={() => openRow(row)}
            >
              {row.title ? formatConversationTitle(row.title) : t("untitled")}
            </button>
          ))}
        </div>
      )}
      {Object.values(targets).map((item) => (
        <RetainedAskSurface
          key={item.contextKey}
          target={item}
          visible={shown && target?.contextKey === item.contextKey}
        />
      ))}
      <AlertDialog
        open={shown && unlinkConfirmOpen && confirmingUnlink != null}
        onOpenChange={setUnlinkConfirmOpen}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("convertConfirmTitle")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("convertConfirmDescription", {
                title: confirmingUnlink?.title ?? "",
              })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                if (confirmingUnlink) detach(confirmingUnlink.id)
              }}
            >
              {t("convertConfirm")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}

function RetainedAskSurface({
  target,
  visible,
}: {
  target: AskConversationDrawerTarget
  visible: boolean
}) {
  const { registerLiveSurfaceKeys } = useAcpActions()
  const conn = useConnection(target.contextKey)
  const creating = useAskConversationDrawerStore(
    (s) => s.creatingKeys[target.contextKey]
  )
  const remembered = useAskConversationDrawerStore((s) =>
    Object.values(s.activeByParent).some(
      (item) => item.contextKey === target.contextKey
    )
  )
  const pruneTarget = useAskConversationDrawerStore((s) => s.pruneTarget)
  const busy =
    creating || conn.status === "prompting" || target.initialSend != null
  const keepLive = visible || busy
  useEffect(() => {
    const source = `ask-panel:${target.contextKey}`
    registerLiveSurfaceKeys(
      source,
      new Set(keepLive ? [target.contextKey] : [])
    )
    return () => registerLiveSurfaceKeys(source, new Set())
  }, [keepLive, target.contextKey, registerLiveSurfaceKeys])
  useEffect(() => {
    if (!remembered && !busy) {
      pruneTarget(target.contextKey)
    }
  }, [remembered, busy, target.contextKey, pruneTarget])
  if (!remembered && !busy) return null
  return (
    <OverlayHostHiddenProvider hidden={!visible}>
      <div
        className={cn(
          "flex min-h-0 flex-1 flex-col",
          !visible && "conversation-tab-hidden invisible absolute inset-0"
        )}
        inert={!visible || undefined}
      >
        <AskPanelBody target={target} visible={visible} />
      </div>
    </OverlayHostHiddenProvider>
  )
}

function AskPanelBody({
  target,
  visible,
}: {
  target: AskConversationDrawerTarget
  visible: boolean
}) {
  const setCreated = useAskConversationDrawerStore((s) => s.setCreated)
  const consumeInitialSend = useAskConversationDrawerStore(
    (s) => s.consumeInitialSend
  )
  const setCreating = useAskConversationDrawerStore((s) => s.setCreating)
  const {
    contextKey,
    kind,
    parentConversationId,
    conversationId,
    agentType,
    folderId,
    workingDir,
  } = target
  // Fixed at mount: the surface pins its runtime session to the id it mounted
  // with (a new ask streams under a draft id), and the row its first send
  // creates must not re-key it. Same for the first message, which the surface
  // reads once.
  const [mountConversationId] = useState(conversationId)
  const [initialSend] = useState(target.initialSend)

  const asks = useLinkedConversations(parentConversationId, kind)
  const listed =
    conversationId != null
      ? asks?.find((row) => row.id === conversationId)
      : undefined
  // Unlinked while on show, the conversation is a root of the workspace list
  // instead.
  const unlinked = useAppWorkspaceStore((s) =>
    conversationId != null
      ? (s.conversations.find((row) => row.id === conversationId) ?? null)
      : null
  )
  const summary = listed ?? unlinked ?? null
  const runFolderId = summary?.folder_id ?? folderId
  const resolvedFolderPath = useAppWorkspaceStore(
    (s) =>
      s.allFolders.find((folder) => folder.id === runFolderId)?.path ?? null
  )
  const resolvedWorkingDir = resolvedFolderPath ?? (workingDir || null)
  // The ask runs in its folder (a new one in the main conversation's, which is
  // where the backend creates it); `draftTarget` is also how the surface finds
  // that folder for a row the workspace list doesn't carry.
  const draftTarget = useMemo(
    () => ({
      kind: "folder" as const,
      folderId: runFolderId,
      workingDir: resolvedWorkingDir ?? "",
    }),
    [runFolderId, resolvedWorkingDir]
  )
  // An ask shows its own folder and can't be moved — the same rule a bound
  // tab follows.
  const folderPickerOverride = useMemo(
    () => ({
      folderId: runFolderId,
      editable: false,
      onSelectFolder: () => {},
      onSelectChatMode: () => {},
    }),
    [runFolderId]
  )
  const createDraftConversation = useCallback(
    // Filed in the folder this surface's agent is running in, whatever the
    // main conversation has done since. The row may land under another
    // conversation than the one passed (asked from an ask, it goes under
    // that ask's main conversation): the drawer follows it there, so its
    // header finds the row in the right ask list.
    async (agent: AgentType, seed: string | undefined) => {
      const created = await createAskConversation(
        parentConversationId,
        runFolderId,
        agent,
        seed
      )
      setCreated(
        contextKey,
        created.conversationId,
        created.parentConversationId
      )
      return created
    },
    [contextKey, parentConversationId, runFolderId, setCreated]
  )
  const handleInitialSendConsumed = useCallback(
    () => consumeInitialSend(contextKey),
    [consumeInitialSend, contextKey]
  )
  const handleCreatingChange = useCallback(
    (creating: boolean) => setCreating(contextKey, creating),
    [contextKey, setCreating]
  )
  // A surface leaving mid-send (the user discarded it) must not leave the
  // drawer thinking a send is still in flight.
  useEffect(
    () => () => setCreating(contextKey, false),
    [contextKey, setCreating]
  )

  return (
    <div className="flex h-full min-h-0 min-w-0 flex-col">
      <CanvasConversationSurface
        contextKey={contextKey}
        conversationId={mountConversationId}
        agentType={agentType}
        draftTarget={draftTarget}
        createDraftConversation={createDraftConversation}
        initialSend={initialSend}
        onInitialSendConsumed={handleInitialSendConsumed}
        onCreatingChange={handleCreatingChange}
        folderPickerOverride={folderPickerOverride}
        checksOpenInDrawer
        isActive={visible}
        connectInBackground={target.initialSend != null}
        className="min-h-0 flex-1"
      />
    </div>
  )
}
