"use client"

import { useCallback, useEffect, useMemo, useState } from "react"
import {
  ClipboardPaste,
  FolderOpen,
  Info,
  PencilLine,
  PlugZap,
  RotateCw,
  Trash2,
  TriangleAlert,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import { useHarnessSlot, useHarnessView } from "@/contexts/harness-view-context"
import { toErrorMessage } from "@/lib/app-error"
import {
  MCP_FILTERS,
  MCP_PROJECT_LIST,
  MCP_PROJECT_PATH,
  openCreateEditor,
  openPasteDialog,
  openProjectEditEditor,
  reloadProjectMcp,
} from "@/lib/harness/mcp-state"
import { mcpProjectRemove, mcpProjectSetEnabled } from "@/lib/mcp/api"
import type { ProjectMcpServer } from "@/lib/mcp/types"
import { cn } from "@/lib/utils"
import { HarnessScroller } from "../harness-scroller"
import { McpDefinitionView } from "./mcp-definition-view"
import {
  joinProjectMcpPath,
  ProjectFolderPickerField,
} from "./mcp-scope-picker"

function ProjectServerCard({
  server,
  projectPath,
  busyKey,
  onToggle,
  onEdit,
  onRemove,
}: {
  server: ProjectMcpServer
  projectPath: string
  busyKey: string | null
  onToggle: (key: string, enabled: boolean) => void
  onEdit: (server: ProjectMcpServer) => void
  onRemove: (key: string) => void
}) {
  const t = useTranslations("Harness.mcp.project")
  const [confirmingDelete, setConfirmingDelete] = useState(false)
  const isBusy = busyKey === server.key
  const transport = server.definition?.type ?? null

  return (
    <li className="min-w-0 space-y-2.5 rounded-xl border bg-card p-3.5">
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <span
              dir="ltr"
              className="truncate font-mono text-sm font-medium text-foreground"
            >
              {server.key}
            </span>
            {transport && (
              <Badge variant="secondary" className="text-2xs uppercase">
                {transport}
              </Badge>
            )}
            {!server.enabled && (
              <Badge
                variant="outline"
                className="text-2xs text-muted-foreground"
              >
                {t("disabledBadge")}
              </Badge>
            )}
            {server.reserved && (
              <Badge
                variant="outline"
                className="border-tone-warning/40 text-2xs text-tone-warning"
              >
                {t("reservedBadge")}
              </Badge>
            )}
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          {!server.reserved && (
            <Switch
              checked={server.enabled}
              disabled={isBusy}
              aria-label={t("toggleAria", { name: server.key })}
              onCheckedChange={(checked) => onToggle(server.key, checked)}
            />
          )}
          {!server.reserved && server.definition && (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              disabled={isBusy}
              aria-label={t("editAria", { name: server.key })}
              title={t("editAria", { name: server.key })}
              onClick={() => onEdit(server)}
            >
              <PencilLine aria-hidden="true" className="size-3.5" />
            </Button>
          )}
          {confirmingDelete ? (
            <div className="flex items-center gap-1">
              <Button
                type="button"
                variant="destructive"
                size="xs"
                disabled={isBusy}
                onClick={() => {
                  setConfirmingDelete(false)
                  onRemove(server.key)
                }}
              >
                {t("confirmDelete")}
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="xs"
                disabled={isBusy}
                onClick={() => setConfirmingDelete(false)}
              >
                {t("cancelDelete")}
              </Button>
            </div>
          ) : (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              disabled={isBusy}
              aria-label={t("deleteAria", { name: server.key })}
              title={t("deleteAria", { name: server.key })}
              onClick={() => setConfirmingDelete(true)}
              className="text-muted-foreground hover:text-destructive"
            >
              <Trash2 aria-hidden="true" className="size-3.5" />
            </Button>
          )}
        </div>
      </div>

      {server.definition ? (
        <McpDefinitionView
          definition={server.definition}
          className={cn(
            "rounded-lg bg-muted/40 px-3 py-2",
            !server.enabled && "opacity-60"
          )}
        />
      ) : (
        <p className="flex items-center gap-1.5 text-xs text-tone-warning">
          <TriangleAlert aria-hidden="true" className="size-3.5 shrink-0" />
          <span>
            {t("invalidEntry", { path: joinProjectMcpPath(projectPath) })}
          </span>
        </p>
      )}
    </li>
  )
}

export function McpProjectView() {
  const t = useTranslations("Harness.mcp.project")
  const tAdd = useTranslations("Harness.mcp.add")
  const { slots } = useHarnessView()
  const [projectPath, setProjectPath] = useHarnessSlot(MCP_PROJECT_PATH)
  const [listState, setListState] = useHarnessSlot(MCP_PROJECT_LIST)
  const [filters] = useHarnessSlot(MCP_FILTERS)
  const [busyKey, setBusyKey] = useState<string | null>(null)

  const trimmedPath = projectPath.trim()

  useEffect(() => {
    void reloadProjectMcp(slots, trimmedPath)
  }, [slots, trimmedPath])

  const handleToggle = useCallback(
    async (key: string, enabled: boolean) => {
      if (!trimmedPath) return
      setBusyKey(key)
      try {
        const result = await mcpProjectSetEnabled({
          projectPath: trimmedPath,
          key,
          enabled,
        })
        setListState((prev) => ({
          ...prev,
          phase: "ready" as const,
          path: trimmedPath,
          result,
          error: null,
        }))
      } catch (err) {
        toast.error(toErrorMessage(err))
      } finally {
        setBusyKey(null)
      }
    },
    [trimmedPath, setListState]
  )

  const handleRemove = useCallback(
    async (key: string) => {
      if (!trimmedPath) return
      setBusyKey(key)
      try {
        const result = await mcpProjectRemove({
          projectPath: trimmedPath,
          key,
        })
        setListState((prev) => ({
          ...prev,
          phase: "ready" as const,
          path: trimmedPath,
          result,
          error: null,
        }))
        toast.success(t("removedToast", { name: key }))
      } catch (err) {
        toast.error(toErrorMessage(err))
      } finally {
        setBusyKey(null)
      }
    },
    [trimmedPath, setListState, t]
  )

  const servers = useMemo(
    () => listState.result?.servers ?? [],
    [listState.result]
  )
  const filteredServers = useMemo(() => {
    const q = filters.text.trim().toLowerCase()
    if (!q) return servers
    return servers.filter((s) => s.key.toLowerCase().includes(q))
  }, [servers, filters.text])

  return (
    <HarnessScroller className="flex-1">
      <div className="mx-auto flex w-full max-w-4xl min-w-0 flex-col gap-4 p-4 sm:p-6">
        <div className="space-y-3 rounded-xl border bg-card/60 p-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <FolderOpen
                aria-hidden="true"
                className="size-4 text-muted-foreground"
              />
              <h3 className="text-sm font-medium">{t("panelTitle")}</h3>
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={!trimmedPath || listState.phase === "loading"}
                onClick={() => void reloadProjectMcp(slots, trimmedPath)}
              >
                <RotateCw
                  aria-hidden="true"
                  className={cn(
                    "size-3.5",
                    listState.phase === "loading" && "animate-spin"
                  )}
                />
                {t("refresh")}
              </Button>
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() =>
                  openPasteDialog(slots, {
                    scope: "project",
                    projectPath: trimmedPath,
                  })
                }
              >
                <ClipboardPaste aria-hidden="true" className="size-3.5" />
                {tAdd("paste")}
              </Button>
              <Button
                type="button"
                size="sm"
                onClick={() =>
                  openCreateEditor(slots, undefined, {
                    scope: "project",
                    projectPath: trimmedPath,
                  })
                }
              >
                <PencilLine aria-hidden="true" className="size-3.5" />
                {tAdd("manual")}
              </Button>
            </div>
          </div>

          <ProjectFolderPickerField
            projectPath={projectPath}
            onProjectPathChange={setProjectPath}
            idPrefix="mcp-project-tab"
          />

          <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
            <span className="min-w-0 truncate">
              {t("targetFile")}{" "}
              <code
                dir="ltr"
                className="rounded bg-muted px-1.5 py-0.5 font-mono text-foreground"
              >
                {listState.result?.configPath ??
                  joinProjectMcpPath(trimmedPath)}
              </code>
            </span>
            {listState.result && (
              <Badge variant="secondary" className="text-2xs">
                {listState.result.exists
                  ? t("serverCount", { count: servers.length })
                  : t("fileNotCreated")}
              </Badge>
            )}
          </div>

          <p className="flex items-start gap-1.5 text-xs text-muted-foreground">
            <Info aria-hidden="true" className="mt-0.5 size-3.5 shrink-0" />
            <span>{t("autoInjectHint")}</span>
          </p>
        </div>

        {listState.error && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2.5 text-xs text-destructive"
          >
            <TriangleAlert
              aria-hidden="true"
              className="mt-0.5 size-4 shrink-0"
            />
            <span className="min-w-0 break-all">{listState.error}</span>
          </div>
        )}

        {listState.result?.parseError && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-lg border border-tone-warning/40 bg-tone-warning/10 px-3 py-2.5 text-xs"
          >
            <TriangleAlert
              aria-hidden="true"
              className="mt-0.5 size-4 shrink-0 text-tone-warning"
            />
            <div className="min-w-0 space-y-0.5">
              <p className="font-medium">{t("parseErrorTitle")}</p>
              <p className="font-mono text-2xs text-muted-foreground">
                {listState.result.parseError}
              </p>
            </div>
          </div>
        )}

        {!trimmedPath ? (
          <div className="flex flex-col items-center gap-2 rounded-xl border border-dashed px-6 py-10 text-center">
            <FolderOpen
              aria-hidden="true"
              className="size-6 text-muted-foreground"
            />
            <p className="text-sm font-medium">{t("noProjectSelected")}</p>
            <p className="max-w-sm text-xs text-muted-foreground">
              {t("noProjectSelectedHint")}
            </p>
          </div>
        ) : listState.phase === "loading" && !listState.result ? (
          <div className="rounded-xl border p-6 text-center text-xs text-muted-foreground">
            {t("loading")}
          </div>
        ) : filteredServers.length === 0 ? (
          <div className="flex flex-col items-center gap-2 rounded-xl border border-dashed px-6 py-10 text-center">
            <PlugZap
              aria-hidden="true"
              className="size-6 text-muted-foreground"
            />
            <p className="text-sm font-medium">
              {servers.length === 0 ? t("emptyTitle") : t("noMatchTitle")}
            </p>
            <p className="max-w-sm text-xs text-muted-foreground">
              {t("emptyHint")}
            </p>
            {servers.length === 0 && (
              <div className="mt-2 flex flex-wrap justify-center gap-2">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={() =>
                    openPasteDialog(slots, {
                      scope: "project",
                      projectPath: trimmedPath,
                    })
                  }
                >
                  <ClipboardPaste aria-hidden="true" className="size-3.5" />
                  {tAdd("paste")}
                </Button>
                <Button
                  type="button"
                  size="sm"
                  onClick={() =>
                    openCreateEditor(slots, undefined, {
                      scope: "project",
                      projectPath: trimmedPath,
                    })
                  }
                >
                  <PencilLine aria-hidden="true" className="size-3.5" />
                  {tAdd("manual")}
                </Button>
              </div>
            )}
          </div>
        ) : (
          <ul aria-label={t("panelTitle")} className="min-w-0 space-y-2.5">
            {filteredServers.map((server) => (
              <ProjectServerCard
                key={server.key}
                server={server}
                projectPath={trimmedPath}
                busyKey={busyKey}
                onToggle={(key, enabled) => void handleToggle(key, enabled)}
                onEdit={(item) =>
                  openProjectEditEditor(slots, trimmedPath, item)
                }
                onRemove={(key) => void handleRemove(key)}
              />
            ))}
          </ul>
        )}
      </div>
    </HarnessScroller>
  )
}
