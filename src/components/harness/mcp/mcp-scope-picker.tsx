"use client"

import { lazy, Suspense, useEffect, useState } from "react"
import { FolderOpen, Globe, Info } from "lucide-react"
import { useTranslations } from "next-intl"

import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import {
  listWorkspaceFoldersForMcp,
  type McpWorkspaceFolder,
} from "@/lib/mcp/api"
import type { McpInstallScope } from "@/lib/mcp/types"
import { cn } from "@/lib/utils"

const LazyDirectoryBrowserDialog = lazy(() =>
  import("@/components/shared/directory-browser-dialog").then((m) => ({
    default: m.DirectoryBrowserDialog,
  }))
)

export function joinProjectMcpPath(projectPath: string): string {
  const trimmed = projectPath.trim().replace(/[\\/]+$/, "")
  if (!trimmed) return ".mcp.json"
  const sep = trimmed.includes("\\") && !trimmed.includes("/") ? "\\" : "/"
  return `${trimmed}${sep}.mcp.json`
}

export function ProjectFolderPickerField({
  projectPath,
  onProjectPathChange,
  autoSelectFirst = true,
  idPrefix = "mcp-project",
}: {
  projectPath: string
  onProjectPathChange: (path: string) => void
  autoSelectFirst?: boolean
  idPrefix?: string
}) {
  const t = useTranslations("Harness.mcp.project")
  const [folders, setFolders] = useState<McpWorkspaceFolder[]>([])
  const [browsing, setBrowsing] = useState(false)

  useEffect(() => {
    let cancelled = false
    void listWorkspaceFoldersForMcp().then((list) => {
      if (cancelled) return
      setFolders(list)
      if (autoSelectFirst && !projectPath.trim() && list.length > 0) {
        onProjectPathChange(list[0].path)
      }
    })
    return () => {
      cancelled = true
    }
    // Load workspace folders once when mounted; initial auto-select only fills empty path.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const matchedFolder = folders.find((f) => f.path === projectPath)

  return (
    <div className="min-w-0 space-y-2">
      {folders.length > 0 && (
        <Select
          value={matchedFolder ? matchedFolder.path : "__custom__"}
          onValueChange={(value) => {
            if (value !== "__custom__") {
              onProjectPathChange(value)
            }
          }}
        >
          <SelectTrigger
            aria-label={t("selectProject")}
            className="h-9 w-full text-xs"
          >
            <SelectValue placeholder={t("selectProjectPlaceholder")} />
          </SelectTrigger>
          <SelectContent position="popper">
            {folders.map((folder) => (
              <SelectItem key={folder.path} value={folder.path}>
                <span className="font-medium">{folder.name}</span>
                <span className="ms-2 font-mono text-2xs text-muted-foreground">
                  {folder.path}
                </span>
              </SelectItem>
            ))}
            {!matchedFolder && projectPath.trim() !== "" && (
              <SelectItem value="__custom__">{projectPath}</SelectItem>
            )}
          </SelectContent>
        </Select>
      )}
      <div className="flex min-w-0 items-center gap-2">
        <Input
          id={`${idPrefix}-path`}
          value={projectPath}
          onChange={(event) => onProjectPathChange(event.target.value)}
          placeholder={t("pathPlaceholder")}
          dir="ltr"
          spellCheck={false}
          autoComplete="off"
          className="h-9 min-w-0 flex-1 font-mono text-xs"
        />
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => setBrowsing(true)}
          className="h-9 shrink-0"
        >
          <FolderOpen aria-hidden="true" className="size-3.5" />
          {t("browse")}
        </Button>
      </div>
      {browsing && (
        <Suspense fallback={null}>
          <LazyDirectoryBrowserDialog
            open={browsing}
            onOpenChange={setBrowsing}
            initialPath={projectPath || undefined}
            title={t("browseTitle")}
            onSelect={(selected) => {
              onProjectPathChange(selected)
              setBrowsing(false)
            }}
          />
        </Suspense>
      )}
    </div>
  )
}

export function McpScopePicker({
  scope,
  onScopeChange,
  projectPath,
  onProjectPathChange,
  overwrite = false,
  onOverwriteChange,
  lockProjectScope = false,
  showOverwrite = true,
  idPrefix = "mcp-scope",
}: {
  scope: McpInstallScope
  onScopeChange: (scope: McpInstallScope) => void
  projectPath: string
  onProjectPathChange: (path: string) => void
  overwrite?: boolean
  onOverwriteChange?: (checked: boolean) => void
  lockProjectScope?: boolean
  showOverwrite?: boolean
  idPrefix?: string
}) {
  const t = useTranslations("Harness.mcp.project")

  return (
    <div className="min-w-0 space-y-3">
      {!lockProjectScope && (
        <div className="space-y-1.5">
          <p className="text-sm font-medium">{t("scopeLabel")}</p>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            <button
              type="button"
              onClick={() => onScopeChange("global")}
              aria-pressed={scope === "global"}
              className={cn(
                "flex items-start gap-2.5 rounded-lg border px-3 py-2.5 text-start transition-colors",
                scope === "global"
                  ? "border-primary bg-primary/5"
                  : "border-border hover:bg-muted/40"
              )}
            >
              <Globe
                aria-hidden="true"
                className="mt-0.5 size-4 shrink-0 text-muted-foreground"
              />
              <span className="min-w-0">
                <span className="block text-xs font-medium">
                  {t("scopeGlobal")}
                </span>
                <span className="block text-2xs text-muted-foreground">
                  {t("scopeGlobalHint")}
                </span>
              </span>
            </button>
            <button
              type="button"
              onClick={() => onScopeChange("project")}
              aria-pressed={scope === "project"}
              className={cn(
                "flex items-start gap-2.5 rounded-lg border px-3 py-2.5 text-start transition-colors",
                scope === "project"
                  ? "border-primary bg-primary/5"
                  : "border-border hover:bg-muted/40"
              )}
            >
              <FolderOpen
                aria-hidden="true"
                className="mt-0.5 size-4 shrink-0 text-muted-foreground"
              />
              <span className="min-w-0">
                <span className="block text-xs font-medium">
                  {t("scopeProject")}
                </span>
                <span className="block text-2xs text-muted-foreground">
                  {t("scopeProjectHint")}
                </span>
              </span>
            </button>
          </div>
        </div>
      )}

      {scope === "project" && (
        <div className="space-y-2.5 rounded-lg border bg-muted/20 p-3">
          <div className="space-y-1.5">
            <label
              htmlFor={`${idPrefix}-path`}
              className="text-xs font-medium text-foreground"
            >
              {t("projectLabel")}
            </label>
            <ProjectFolderPickerField
              projectPath={projectPath}
              onProjectPathChange={onProjectPathChange}
              idPrefix={idPrefix}
            />
          </div>

          <p className="text-2xs text-muted-foreground">
            {t("targetFile")}{" "}
            <code
              dir="ltr"
              className="rounded bg-muted px-1.5 py-0.5 font-mono text-foreground"
            >
              {joinProjectMcpPath(projectPath)}
            </code>
          </p>

          {showOverwrite && onOverwriteChange && (
            <label className="flex cursor-pointer items-center gap-2 text-xs">
              <Checkbox
                checked={overwrite}
                onCheckedChange={(checked) =>
                  onOverwriteChange(checked === true)
                }
              />
              <span>{t("overwriteExisting")}</span>
            </label>
          )}

          <p className="flex items-start gap-1.5 text-2xs text-muted-foreground">
            <Info aria-hidden="true" className="mt-0.5 size-3.5 shrink-0" />
            <span>{t("autoInjectHint")}</span>
          </p>
        </div>
      )}
    </div>
  )
}
