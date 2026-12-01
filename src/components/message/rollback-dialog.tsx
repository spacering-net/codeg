"use client"

import { useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import {
  AlertTriangle,
  FileMinus2,
  FilePenLine,
  FilePlus2,
  Loader2,
  MessageSquareOff,
  RotateCcw,
  Undo2,
} from "lucide-react"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { ScrollArea } from "@/components/ui/scroll-area"
import { cn } from "@/lib/utils"
import { toErrorMessage } from "@/lib/app-error"
import {
  conversationRollbackPreview,
  type RollbackFileChange,
  type RollbackMode,
  type RollbackPreviewResponse,
} from "@/lib/api"
import type { AgentType } from "@/lib/types"

/**
 * Agents currently enabled for per-message conversation & workspace rollback.
 * Keep in sync with `supports_rollback_agent` in `src-tauri/crates/codeg-acp/src/acp/rollback.rs`.
 */
export function isRollbackSupportedAgent(
  agent: AgentType | null | undefined
): boolean {
  return agent === "claude_code" || agent === "antigravity"
}

export interface RollbackTargetInfo {
  turnId: string
  turnIndex: number
  agentMessageId: string | null
  clientMessageId: string | null
  promptText: string
}

interface RollbackDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  conversationId: number | null
  folderId: number | null
  connectionId: string | null
  target: RollbackTargetInfo | null
  executing: boolean
  onConfirm: (options: {
    mode: RollbackMode
    refillComposer: boolean
  }) => Promise<void>
}

function chooseDefaultMode(preview: RollbackPreviewResponse): RollbackMode {
  if (preview.canRollbackConversation && preview.canRollbackWorkspace) {
    return "both"
  }
  if (preview.canRollbackConversation) {
    return "conversation"
  }
  return "workspace"
}

function FileChangeRow({ item }: { item: RollbackFileChange }) {
  const t = useTranslations("Folder.chat.rollback")
  const meta =
    item.kind === "restore"
      ? {
          icon: FilePlus2,
          label: t("fileRestore"),
          color: "text-emerald-600 dark:text-emerald-400",
        }
      : item.kind === "delete"
        ? {
            icon: FileMinus2,
            label: t("fileDelete"),
            color: "text-destructive",
          }
        : {
            icon: FilePenLine,
            label: t("fileRevert"),
            color: "text-amber-600 dark:text-amber-400",
          }
  const Icon = meta.icon
  return (
    <div className="flex items-center gap-2 py-1 text-xs">
      <Icon className={cn("h-3.5 w-3.5 shrink-0", meta.color)} />
      <span className={cn("w-10 shrink-0 font-medium", meta.color)}>
        {meta.label}
      </span>
      <span className="min-w-0 flex-1 truncate font-mono text-foreground/90">
        {item.path}
      </span>
    </div>
  )
}

export function RollbackDialog({
  open,
  onOpenChange,
  conversationId,
  folderId,
  connectionId,
  target,
  executing,
  onConfirm,
}: RollbackDialogProps) {
  const t = useTranslations("Folder.chat.rollback")
  const requestKey =
    open && target && conversationId != null && folderId != null
      ? `${conversationId}:${folderId}:${target.turnId}:${target.turnIndex}:${connectionId ?? ""}`
      : null

  const [previewState, setPreviewState] = useState<{
    key: string | null
    preview: RollbackPreviewResponse | null
    error: string | null
  }>({ key: null, preview: null, error: null })
  const [selectedMode, setSelectedMode] = useState<{
    key: string | null
    mode: RollbackMode
  }>({ key: null, mode: "both" })
  const [refillState, setRefillState] = useState<{
    key: string | null
    value: boolean
  }>({ key: null, value: true })

  useEffect(() => {
    if (!requestKey || !target || conversationId == null || folderId == null) {
      return
    }
    let cancelled = false

    conversationRollbackPreview({
      conversationId,
      folderId,
      turnId: target.turnId,
      turnIndex: target.turnIndex,
      agentMessageId: target.agentMessageId,
      clientMessageId: target.clientMessageId,
      promptText: target.promptText,
      connectionId,
    })
      .then((res) => {
        if (cancelled) return
        setPreviewState({ key: requestKey, preview: res, error: null })
        setSelectedMode({ key: requestKey, mode: chooseDefaultMode(res) })
      })
      .catch((err) => {
        if (cancelled) return
        setPreviewState({
          key: requestKey,
          preview: null,
          error: toErrorMessage(err),
        })
      })

    return () => {
      cancelled = true
    }
  }, [requestKey, target, conversationId, folderId, connectionId])

  const loading = requestKey !== null && previewState.key !== requestKey
  const preview =
    requestKey !== null && previewState.key === requestKey
      ? previewState.preview
      : null
  const previewError =
    requestKey !== null && previewState.key === requestKey
      ? previewState.error
      : null
  const mode: RollbackMode =
    selectedMode.key === requestKey
      ? selectedMode.mode
      : preview
        ? chooseDefaultMode(preview)
        : "both"
  const setMode = (next: RollbackMode) =>
    setSelectedMode({ key: requestKey, mode: next })
  const refillComposer =
    refillState.key === requestKey ? refillState.value : true
  const setRefillComposer = (next: boolean) =>
    setRefillState({ key: requestKey, value: next })

  const canBoth =
    !!preview && preview.canRollbackConversation && preview.canRollbackWorkspace
  const canConv = !!preview && preview.canRollbackConversation
  const canWs = !!preview && preview.canRollbackWorkspace
  const canSubmit =
    !loading &&
    !executing &&
    !!preview &&
    ((mode === "both" && canBoth) ||
      (mode === "conversation" && canConv) ||
      (mode === "workspace" && canWs))

  const showFiles = mode === "both" || mode === "workspace"
  const promptSnippet = target?.promptText.trim() ?? ""

  const reasonLabel = (reason?: string | null) => {
    switch (reason) {
      case "no_checkpoint":
        return t("reasonNoCheckpoint")
      case "unsupported_agent":
        return t("reasonUnsupportedAgent")
      case "connection_required":
        return t("reasonConnectionRequired")
      case "missing_cursor":
        return t("reasonMissingCursor")
      case "no_session":
        return t("reasonNoSession")
      default:
        return reason ?? ""
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => !executing && onOpenChange(next)}
    >
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Undo2 className="h-4 w-4" />
            {t("title")}
          </DialogTitle>
          <DialogDescription>{t("description")}</DialogDescription>
        </DialogHeader>

        {promptSnippet ? (
          <div className="rounded-md border bg-muted/40 px-3 py-2 text-xs text-muted-foreground">
            <div className="mb-0.5 font-medium text-foreground/80">
              {t("targetMessage")}
            </div>
            <p className="line-clamp-2 whitespace-pre-wrap break-words">
              {promptSnippet}
            </p>
          </div>
        ) : null}

        {loading ? (
          <div className="flex items-center justify-center gap-2 py-8 text-sm text-muted-foreground">
            <Loader2 className="h-4 w-4 animate-spin" />
            {t("loadingPreview")}
          </div>
        ) : previewError ? (
          <div className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 p-3 text-xs text-destructive">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
            <span className="break-words">{previewError}</span>
          </div>
        ) : preview ? (
          <div className="space-y-3">
            <div className="grid gap-2">
              <button
                type="button"
                disabled={!canBoth || executing}
                onClick={() => setMode("both")}
                className={cn(
                  "flex items-start gap-3 rounded-lg border p-3 text-left transition-colors",
                  mode === "both" && canBoth
                    ? "border-primary bg-primary/5"
                    : "border-border hover:bg-muted/40",
                  (!canBoth || executing) && "cursor-not-allowed opacity-50"
                )}
              >
                <RotateCcw className="mt-0.5 h-4 w-4 shrink-0 text-primary" />
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-medium">{t("modeBoth")}</div>
                  <div className="text-xs text-muted-foreground">
                    {t("modeBothDesc")}
                  </div>
                </div>
              </button>

              <button
                type="button"
                disabled={!canConv || executing}
                onClick={() => setMode("conversation")}
                className={cn(
                  "flex items-start gap-3 rounded-lg border p-3 text-left transition-colors",
                  mode === "conversation" && canConv
                    ? "border-primary bg-primary/5"
                    : "border-border hover:bg-muted/40",
                  (!canConv || executing) && "cursor-not-allowed opacity-50"
                )}
              >
                <MessageSquareOff className="mt-0.5 h-4 w-4 shrink-0 text-muted-foreground" />
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-medium">
                    {t("modeConversation")}
                  </div>
                  <div className="text-xs text-muted-foreground">
                    {canConv
                      ? t("modeConversationDesc")
                      : reasonLabel(preview.conversationReason)}
                  </div>
                </div>
              </button>

              <button
                type="button"
                disabled={!canWs || executing}
                onClick={() => setMode("workspace")}
                className={cn(
                  "flex items-start gap-3 rounded-lg border p-3 text-left transition-colors",
                  mode === "workspace" && canWs
                    ? "border-primary bg-primary/5"
                    : "border-border hover:bg-muted/40",
                  (!canWs || executing) && "cursor-not-allowed opacity-50"
                )}
              >
                <Undo2 className="mt-0.5 h-4 w-4 shrink-0 text-muted-foreground" />
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-medium">
                    {t("modeWorkspace")}
                  </div>
                  <div className="text-xs text-muted-foreground">
                    {canWs
                      ? t("modeWorkspaceDesc")
                      : reasonLabel(preview.workspaceReason)}
                  </div>
                </div>
              </button>
            </div>

            {showFiles && canWs ? (
              <div className="rounded-md border bg-muted/20 p-3">
                <div className="mb-1.5 flex items-center justify-between text-xs font-medium">
                  <span>
                    {t("affectedFilesTitle", { count: preview.totalFiles })}
                  </span>
                  {preview.truncated ? (
                    <span className="text-muted-foreground">
                      {t("truncatedHint")}
                    </span>
                  ) : null}
                </div>
                {preview.files.length === 0 ? (
                  <p className="text-xs text-muted-foreground">
                    {t("noWorkspaceChanges")}
                  </p>
                ) : (
                  <ScrollArea className="max-h-40 pr-2">
                    <div className="divide-y divide-border/50">
                      {preview.files.map((item) => (
                        <FileChangeRow
                          key={`${item.kind}:${item.path}`}
                          item={item}
                        />
                      ))}
                    </div>
                  </ScrollArea>
                )}
              </div>
            ) : null}

            {promptSnippet ? (
              <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground select-none">
                <Checkbox
                  checked={refillComposer}
                  onCheckedChange={(checked) =>
                    setRefillComposer(checked === true)
                  }
                  disabled={executing}
                />
                <span>{t("refillComposer")}</span>
              </label>
            ) : null}
          </div>
        ) : null}

        <DialogFooter>
          <Button
            variant="ghost"
            onClick={() => onOpenChange(false)}
            disabled={executing}
          >
            {t("cancel")}
          </Button>
          <Button
            variant="destructive"
            disabled={!canSubmit}
            onClick={() => void onConfirm({ mode, refillComposer })}
          >
            {executing ? (
              <>
                <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                {t("rollingBack")}
              </>
            ) : (
              t("confirm")
            )}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
