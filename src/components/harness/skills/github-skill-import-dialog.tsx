"use client"

import { useMemo, useState } from "react"
import {
  AlertTriangle,
  Check,
  FolderOpen,
  GitBranch,
  Globe,
  Loader2,
  Search,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { DirectoryBrowserDialog } from "@/components/shared/directory-browser-dialog"
import { Badge } from "@/components/ui/badge"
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
import { useHarnessView } from "@/contexts/harness-view-context"
import {
  githubSkillsInstall,
  githubSkillsScan,
  type DiscoveredGithubSkill,
  type GithubSkillInstallScope,
  type GithubSkillsScanResponse,
} from "@/lib/api"
import {
  closeSkillsDialog,
  reloadSkills,
  type GithubImportDialog,
} from "@/lib/harness/skills-state"
import type { SkillsModel } from "@/lib/skills/model"
import type { AgentType } from "@/lib/types"
import { cn } from "@/lib/utils"
import { toErrorMessage } from "@/lib/app-error"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"

import { McpDialogFrame } from "../mcp/mcp-dialog-frame"
import { useSkillsLabels } from "./use-skills-labels"

const PROJECT_TARGET_PRESETS = [
  { dir: ".agents/skills", labelKey: "targetShared" },
  { dir: ".opencode/skills", labelKey: "targetOpenCode" },
  { dir: ".grok/skills", labelKey: "targetGrok" },
  { dir: ".claude/skills", labelKey: "targetClaude" },
  { dir: ".codex/skills", labelKey: "targetCodex" },
  { dir: ".gemini/skills", labelKey: "targetGemini" },
  { dir: ".cursor/skills", labelKey: "targetCursor" },
] as const

export function GithubSkillImportDialogView({
  dialog,
  model,
}: {
  dialog: GithubImportDialog
  model: SkillsModel | null
}) {
  const t = useTranslations("Harness.skills.githubImport")
  const { slots } = useHarnessView()
  const labels = useSkillsLabels()
  const folders = useAppWorkspaceStore((s) => s.folders)
  const activeFolderId = useAppWorkspaceStore((s) => s.activeFolderId)

  const [repo, setRepo] = useState("")
  const [subpath, setSubpath] = useState("")
  const [branch, setBranch] = useState("")
  const [scanning, setScanning] = useState(false)
  const [scanError, setScanError] = useState<string | null>(null)
  const [scanResult, setScanResult] = useState<GithubSkillsScanResponse | null>(
    null
  )
  const [filterText, setFilterText] = useState("")
  const [selectedPaths, setSelectedPaths] = useState<Set<string>>(new Set())

  const [scope, setScope] = useState<GithubSkillInstallScope>("global")
  const [selectedGlobalAgents, setSelectedGlobalAgents] = useState<
    Set<AgentType>
  >(new Set())
  const [projectPath, setProjectPath] = useState<string>(() => {
    const active = folders.find((f) => f.id === activeFolderId) ?? folders[0]
    return active?.path ?? ""
  })
  const [projectTargetDir, setProjectTargetDir] = useState(".agents/skills")
  const [overwrite, setOverwrite] = useState(false)
  const [browsingProject, setBrowsingProject] = useState(false)
  const [installing, setInstalling] = useState(false)
  const [installError, setInstallError] = useState<string | null>(null)

  const availableAgents = useMemo<AgentType[]>(() => {
    if (model && model.agents.length > 0) {
      return model.agents.map((a) => a.agent)
    }
    return ["open_code", "grok", "antigravity", "claude_code", "codex"]
  }, [model])

  const filteredSkills = useMemo<DiscoveredGithubSkill[]>(() => {
    if (!scanResult) return []
    const q = filterText.trim().toLowerCase()
    if (!q) return scanResult.skills
    return scanResult.skills.filter(
      (s) =>
        s.name.toLowerCase().includes(q) ||
        s.suggestedId.toLowerCase().includes(q) ||
        s.relPath.toLowerCase().includes(q) ||
        (s.description ?? "").toLowerCase().includes(q)
    )
  }, [scanResult, filterText])

  const allFilteredSelected =
    filteredSkills.length > 0 &&
    filteredSkills.every((s) => selectedPaths.has(s.relPath))

  const handleClose = () => {
    if (scanning || installing) return
    closeSkillsDialog(slots, dialog.id)
  }

  const handleScan = async () => {
    if (!repo.trim() || scanning || installing) return
    setScanning(true)
    setScanError(null)
    setInstallError(null)
    try {
      const res = await githubSkillsScan({
        repo: repo.trim(),
        subpath: subpath.trim() || null,
        branch: branch.trim() || null,
      })
      setScanResult(res)
      setFilterText("")
      // Auto-select all discovered skills when only a handful exist, else none
      setSelectedPaths(
        res.skills.length > 0 && res.skills.length <= 5
          ? new Set(res.skills.map((s) => s.relPath))
          : new Set()
      )
    } catch (err) {
      setScanResult(null)
      setSelectedPaths(new Set())
      setScanError(toErrorMessage(err))
    } finally {
      setScanning(false)
    }
  }

  const toggleSkill = (relPath: string) => {
    setSelectedPaths((prev) => {
      const next = new Set(prev)
      if (next.has(relPath)) next.delete(relPath)
      else next.add(relPath)
      return next
    })
  }

  const toggleAllFiltered = () => {
    setSelectedPaths((prev) => {
      const next = new Set(prev)
      if (allFilteredSelected) {
        for (const s of filteredSkills) next.delete(s.relPath)
      } else {
        for (const s of filteredSkills) next.add(s.relPath)
      }
      return next
    })
  }

  const toggleGlobalAgent = (agent: AgentType) => {
    setSelectedGlobalAgents((prev) => {
      const next = new Set(prev)
      if (next.has(agent)) next.delete(agent)
      else next.add(agent)
      return next
    })
  }

  const selectedItems = useMemo(() => {
    if (!scanResult) return []
    return scanResult.skills
      .filter((s) => selectedPaths.has(s.relPath))
      .map((s) => ({ relPath: s.relPath, skillId: s.suggestedId }))
  }, [scanResult, selectedPaths])

  const canInstall =
    !scanning &&
    !installing &&
    !!scanResult &&
    selectedItems.length > 0 &&
    (scope === "global" || projectPath.trim().length > 0)

  const handleInstall = async () => {
    if (!canInstall || !scanResult) return
    setInstalling(true)
    setInstallError(null)
    try {
      const res = await githubSkillsInstall({
        scanId: scanResult.scanId,
        items: selectedItems,
        scope,
        overwrite,
        globalAgents:
          scope === "global" ? Array.from(selectedGlobalAgents) : [],
        projectPath: scope === "project" ? projectPath.trim() : null,
        projectTargetDir: scope === "project" ? projectTargetDir : null,
      })

      reloadSkills(slots)

      if (res.installed.length > 0) {
        toast.success(
          res.skipped.length > 0
            ? t("installPartial", {
                installed: res.installed.length,
                skipped: res.skipped.length,
              })
            : t("installSuccess", { count: res.installed.length })
        )
        closeSkillsDialog(slots, dialog.id)
      } else if (res.skipped.length > 0) {
        setInstallError(
          t("installAllSkipped", {
            count: res.skipped.length,
            reasons: res.skipped
              .map((s) => `${s.skillId}: ${s.reason}`)
              .join("; "),
          })
        )
      }
    } catch (err) {
      setInstallError(toErrorMessage(err))
    } finally {
      setInstalling(false)
    }
  }

  return (
    <>
      <McpDialogFrame
        title={t("title")}
        description={t("description")}
        onRequestClose={handleClose}
        size="wide"
        footer={
          <div className="flex w-full items-center justify-between gap-2">
            <label className="flex cursor-pointer items-center gap-2 text-xs text-muted-foreground select-none">
              <Checkbox
                checked={overwrite}
                onCheckedChange={(v) => setOverwrite(v === true)}
                disabled={installing}
              />
              <span>{t("overwriteExisting")}</span>
            </label>
            <div className="flex items-center gap-2">
              <Button
                type="button"
                variant="ghost"
                onClick={handleClose}
                disabled={scanning || installing}
              >
                {t("cancel")}
              </Button>
              <Button
                type="button"
                disabled={!canInstall}
                onClick={() => void handleInstall()}
              >
                {installing ? (
                  <>
                    <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                    {t("installing")}
                  </>
                ) : (
                  t("installButton", { count: selectedItems.length })
                )}
              </Button>
            </div>
          </div>
        }
      >
        <div className="space-y-4">
          {/* Step 1: Repository & Scan */}
          <div className="space-y-3 rounded-lg border bg-muted/20 p-3.5">
            <div className="space-y-1.5">
              <label className="text-xs font-medium text-foreground">
                {t("repoLabel")}
              </label>
              <div className="flex gap-2">
                <Input
                  value={repo}
                  onChange={(e) => setRepo(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault()
                      void handleScan()
                    }
                  }}
                  placeholder={t("repoPlaceholder")}
                  disabled={scanning || installing}
                  className="flex-1"
                />
                <Button
                  type="button"
                  onClick={() => void handleScan()}
                  disabled={!repo.trim() || scanning || installing}
                >
                  {scanning ? (
                    <>
                      <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                      {t("scanning")}
                    </>
                  ) : (
                    <>
                      <Search className="mr-1.5 h-3.5 w-3.5" />
                      {t("scanButton")}
                    </>
                  )}
                </Button>
              </div>
            </div>

            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <div className="space-y-1">
                <label className="text-xs text-muted-foreground">
                  {t("subpathLabel")}
                </label>
                <Input
                  value={subpath}
                  onChange={(e) => setSubpath(e.target.value)}
                  placeholder={t("subpathPlaceholder")}
                  disabled={scanning || installing}
                />
              </div>
              <div className="space-y-1">
                <label className="text-xs text-muted-foreground">
                  {t("branchLabel")}
                </label>
                <Input
                  value={branch}
                  onChange={(e) => setBranch(e.target.value)}
                  placeholder={t("branchPlaceholder")}
                  disabled={scanning || installing}
                />
              </div>
            </div>

            {scanError ? (
              <div className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 p-2.5 text-xs text-destructive">
                <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
                <span className="break-words">{scanError}</span>
              </div>
            ) : null}
          </div>

          {/* Step 2: Discovered Skills */}
          {scanResult ? (
            <div className="space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2 text-xs">
                  <GitBranch className="h-3.5 w-3.5 text-muted-foreground" />
                  <span className="font-medium">{scanResult.displayRepo}</span>
                  <Badge variant="secondary" className="text-[0.6875rem]">
                    {scanResult.resolvedBranch}
                  </Badge>
                  <span className="text-muted-foreground">
                    {t("foundCount", { count: scanResult.skills.length })}
                  </span>
                </div>
                {scanResult.skills.length > 0 ? (
                  <div className="flex items-center gap-2">
                    {scanResult.skills.length > 5 ? (
                      <Input
                        value={filterText}
                        onChange={(e) => setFilterText(e.target.value)}
                        placeholder={t("filterPlaceholder")}
                        className="h-7 w-44 text-xs"
                      />
                    ) : null}
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-7 text-xs"
                      onClick={toggleAllFiltered}
                    >
                      {allFilteredSelected ? t("deselectAll") : t("selectAll")}
                    </Button>
                  </div>
                ) : null}
              </div>

              {scanResult.skills.length === 0 ? (
                <div className="rounded-lg border border-dashed p-6 text-center text-xs text-muted-foreground">
                  {t("emptyScan")}
                </div>
              ) : (
                <div className="max-h-56 divide-y overflow-y-auto rounded-lg border">
                  {filteredSkills.map((skill) => {
                    const checked = selectedPaths.has(skill.relPath)
                    return (
                      <label
                        key={skill.relPath || skill.suggestedId}
                        className={cn(
                          "flex cursor-pointer items-start gap-3 px-3 py-2.5 transition-colors hover:bg-muted/40",
                          checked && "bg-primary/5"
                        )}
                      >
                        <Checkbox
                          checked={checked}
                          onCheckedChange={() => toggleSkill(skill.relPath)}
                          className="mt-0.5"
                          disabled={installing}
                        />
                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span className="text-sm font-medium">
                              {skill.name}
                            </span>
                            <span className="font-mono text-[0.6875rem] text-muted-foreground">
                              {skill.suggestedId}
                            </span>
                            {skill.existsInGlobal ? (
                              <Badge
                                variant="outline"
                                className="text-[0.625rem]"
                              >
                                {t("existsInGlobalBadge")}
                              </Badge>
                            ) : null}
                          </div>
                          {skill.description ? (
                            <p className="mt-0.5 line-clamp-2 text-xs text-muted-foreground">
                              {skill.description}
                            </p>
                          ) : null}
                          <div className="mt-1 flex items-center gap-2 text-[0.6875rem] text-muted-foreground/80">
                            <span className="truncate font-mono">
                              {skill.relPath || "."}
                            </span>
                            <span>·</span>
                            <span>
                              {t("fileCount", { count: skill.fileCount })}
                            </span>
                          </div>
                        </div>
                      </label>
                    )
                  })}
                </div>
              )}

              {/* Step 3: Install Destination (Global vs Project) */}
              {scanResult.skills.length > 0 ? (
                <div className="space-y-3 rounded-lg border p-3.5">
                  <div className="text-xs font-medium text-foreground">
                    {t("destinationTitle")}
                  </div>
                  <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                    <button
                      type="button"
                      disabled={installing}
                      onClick={() => setScope("global")}
                      className={cn(
                        "flex items-start gap-2.5 rounded-lg border p-2.5 text-left transition-colors",
                        scope === "global"
                          ? "border-primary bg-primary/5"
                          : "border-border hover:bg-muted/40"
                      )}
                    >
                      <Globe className="mt-0.5 h-4 w-4 shrink-0 text-primary" />
                      <div className="min-w-0">
                        <div className="text-xs font-medium">
                          {t("scopeGlobal")}
                        </div>
                        <div className="text-[0.6875rem] text-muted-foreground">
                          {t("scopeGlobalDesc")}
                        </div>
                      </div>
                    </button>

                    <button
                      type="button"
                      disabled={installing}
                      onClick={() => setScope("project")}
                      className={cn(
                        "flex items-start gap-2.5 rounded-lg border p-2.5 text-left transition-colors",
                        scope === "project"
                          ? "border-primary bg-primary/5"
                          : "border-border hover:bg-muted/40"
                      )}
                    >
                      <FolderOpen className="mt-0.5 h-4 w-4 shrink-0 text-primary" />
                      <div className="min-w-0">
                        <div className="text-xs font-medium">
                          {t("scopeProject")}
                        </div>
                        <div className="text-[0.6875rem] text-muted-foreground">
                          {t("scopeProjectDesc")}
                        </div>
                      </div>
                    </button>
                  </div>

                  {scope === "global" ? (
                    <div className="space-y-1.5">
                      <div className="text-xs text-muted-foreground">
                        {t("globalAgentsHint")}
                      </div>
                      <div className="flex flex-wrap gap-1.5">
                        {availableAgents.map((agent) => {
                          const active = selectedGlobalAgents.has(agent)
                          return (
                            <button
                              key={agent}
                              type="button"
                              disabled={installing}
                              onClick={() => toggleGlobalAgent(agent)}
                              className={cn(
                                "inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-xs transition-colors",
                                active
                                  ? "border-primary bg-primary/10 text-primary"
                                  : "border-border text-muted-foreground hover:bg-muted/50"
                              )}
                            >
                              {active ? <Check className="h-3 w-3" /> : null}
                              <span>{labels.agent(agent)}</span>
                            </button>
                          )
                        })}
                      </div>
                    </div>
                  ) : (
                    <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                      <div className="space-y-1">
                        <label className="text-xs text-muted-foreground">
                          {t("projectFolderLabel")}
                        </label>
                        <div className="flex gap-1.5">
                          {folders.length > 0 ? (
                            <Select
                              value={
                                folders.some((f) => f.path === projectPath)
                                  ? projectPath
                                  : "__custom__"
                              }
                              onValueChange={(val) => {
                                if (val === "__custom__") {
                                  setBrowsingProject(true)
                                } else {
                                  setProjectPath(val)
                                }
                              }}
                              disabled={installing}
                            >
                              <SelectTrigger className="h-8 flex-1 text-xs">
                                <SelectValue
                                  placeholder={t("projectFolderPlaceholder")}
                                />
                              </SelectTrigger>
                              <SelectContent>
                                {folders.map((folder) => (
                                  <SelectItem
                                    key={folder.id}
                                    value={folder.path}
                                  >
                                    {folder.alias || folder.name}
                                  </SelectItem>
                                ))}
                                <SelectItem value="__custom__">
                                  {t("browseCustomFolder")}
                                </SelectItem>
                              </SelectContent>
                            </Select>
                          ) : (
                            <Input
                              value={projectPath}
                              onChange={(e) => setProjectPath(e.target.value)}
                              placeholder={t("projectFolderPlaceholder")}
                              className="h-8 flex-1 text-xs"
                              disabled={installing}
                            />
                          )}
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            className="h-8 shrink-0 px-2.5 text-xs"
                            onClick={() => setBrowsingProject(true)}
                            disabled={installing}
                          >
                            <FolderOpen className="h-3.5 w-3.5" />
                          </Button>
                        </div>
                        {projectPath ? (
                          <div className="truncate font-mono text-[0.6875rem] text-muted-foreground">
                            {projectPath}
                          </div>
                        ) : null}
                      </div>

                      <div className="space-y-1">
                        <label className="text-xs text-muted-foreground">
                          {t("projectTargetLabel")}
                        </label>
                        <Select
                          value={projectTargetDir}
                          onValueChange={setProjectTargetDir}
                          disabled={installing}
                        >
                          <SelectTrigger className="h-8 text-xs">
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            {PROJECT_TARGET_PRESETS.map((preset) => (
                              <SelectItem key={preset.dir} value={preset.dir}>
                                {t(preset.labelKey)} ({preset.dir})
                              </SelectItem>
                            ))}
                          </SelectContent>
                        </Select>
                      </div>
                    </div>
                  )}
                </div>
              ) : null}
            </div>
          ) : null}

          {installError ? (
            <div className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 p-2.5 text-xs text-destructive">
              <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
              <span className="break-words">{installError}</span>
            </div>
          ) : null}
        </div>
      </McpDialogFrame>

      <DirectoryBrowserDialog
        open={browsingProject}
        onOpenChange={setBrowsingProject}
        onSelect={(picked) => setProjectPath(picked)}
        title={t("projectFolderLabel")}
      />
    </>
  )
}
