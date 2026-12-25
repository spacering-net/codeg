"use client"

import { useEffect, useMemo, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { BookmarkPlus, LayoutTemplate, Trash2 } from "lucide-react"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { AgentInstanceSelect } from "@/components/agents/instance-picker"
import { AgentSelector } from "@/components/chat/agent-selector"
import {
  TaskMessageComposer,
  type TaskMessageComposerHandle,
} from "./task-message-composer"
import {
  AgentConfigSection,
  effectiveSelections,
  snapshotLabels,
  useBooleanOptionLabels,
} from "@/components/automations/agent-config-section"
import { useAgentOptions } from "@/components/automations/use-agent-options"
import { agentPickKind, storedAgentPick } from "@/lib/agent-pick"
import { getAgentLabel } from "@/lib/custom-agents"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { BranchPicker } from "@/components/shared/branch-picker"
import { FolderSelect } from "@/components/shared/folder-select"
import { useScrollbarSafeDismiss } from "@/hooks/use-scrollbar-safe-dismiss"
import {
  workTaskGet,
  workTaskSettingsEffective,
  workTaskTemplateDelete,
  workTaskTemplateList,
  workTaskTemplateSave,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { randomUUID } from "@/lib/utils"
import type {
  AgentType,
  WorkTask,
  WorkTaskConfig,
  WorkTaskConversationSelection,
  WorkTaskDraft,
  WorkTaskTemplate,
} from "@/lib/types"
import { TaskConversationSelection } from "./task-conversation-selection"
import { useDictationSend } from "./use-dictation-send"
import { taskConversationSettling } from "./use-open-task-conversation"

/** How an edit treats the task's selector tuple (see `workTaskUpdate`). */
export interface TaskEditorSubmitFlags {
  selectionUntouched?: boolean
  selectionReset?: boolean
  selectorOnly?: boolean
}

interface TaskEditorDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** Existing task to edit, or null for a blank create. */
  task: WorkTask | null
  /** Preselected folder for a create (the board's folder filter, the aux
   *  panel's project, or the project of the conversation a message is in). */
  defaultFolderId: number | null
  /** Seed text for a create from a chat message (`TaskFromMessageHost`). */
  prefillText?: string | null
  onSubmit: (
    draft: WorkTaskDraft,
    flags?: TaskEditorSubmitFlags
  ) => Promise<void>
}

/**
 * Create/edit a task, laid out like the automation editor: borderless title,
 * the agent pill above the real conversation composer (rich text +
 * @-mentions) with the ACP-probed mode/model bar inside the box, and a Target
 * section for the folder. The agent controls prefill from the folder's
 * EFFECTIVE task settings, and what they SHOW is saved with the task: a task
 * runs with the agent / mode / options it was created (or explicitly edited)
 * with, never with later folder settings (codeg#1179).
 *
 * A task that already has a conversation keeps its agent (locked here and on
 * the server). Its model / options are the conversation's own — shown
 * read-only with "Open conversation to change", and the next retry / return /
 * merge continues that conversation with them.
 */
export function TaskEditorDialog({
  open,
  onOpenChange,
  task,
  defaultFolderId,
  prefillText,
  onSubmit,
}: TaskEditorDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="flex max-h-[85vh] flex-col gap-0 overflow-hidden p-0 sm:max-w-[40rem]">
        {/* Remount per open so a reopened editor never leaks previous state. */}
        {open ? (
          <TaskEditorBody
            task={task}
            defaultFolderId={defaultFolderId}
            prefillText={prefillText ?? null}
            onSubmit={onSubmit}
            onCancel={() => onOpenChange(false)}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  )
}

function TaskEditorBody({
  task,
  defaultFolderId,
  prefillText,
  onSubmit,
  onCancel,
}: {
  task: WorkTask | null
  defaultFolderId: number | null
  prefillText: string | null
  onSubmit: (
    draft: WorkTaskDraft,
    flags?: TaskEditorSubmitFlags
  ) => Promise<void>
  onCancel: () => void
}) {
  const t = useTranslations("Tasks")
  // The upload-in-flight message is the conversation composer's own.
  const tChat = useTranslations("Folder.chat.messageInput")
  const folders = useAppWorkspaceStore((s) => s.folders)
  // Tasks bind to project roots only (never worktrees / chat scratch dirs).
  const projectFolders = useMemo(
    () => folders.filter((f) => f.parent_id == null && f.kind === "regular"),
    [folders]
  )

  // A create seeded from a chat message: the text becomes the description and
  // its first line (trimmed) the suggested title.
  const seededText = task == null ? (prefillText ?? "") : ""
  const [title, setTitle] = useState(
    task?.title ?? seededText.split("\n")[0]?.trim().slice(0, 80) ?? ""
  )
  const [prompt, setPrompt] = useState(task?.config?.display_text ?? seededText)
  const [folderId, setFolderId] = useState<number | null>(
    task?.folder_id ?? defaultFolderId ?? projectFolders[0]?.id ?? null
  )
  // The branch this task is for. "" = the project folder's current branch when
  // the task starts, which is what every task did before the choice existed.
  // The REQUEST, never the recorded base: this is what the next save writes
  // back, and a task that branched from the checkout by accident must not come
  // out of the editor asking for that branch by name.
  const [baseBranch, setBaseBranch] = useState(task?.config?.base_branch ?? "")
  // `agentDirty` = the user explicitly chose agent/mode/config for THIS task.
  // While clean, the controls display the folder's effective task settings and
  // the draft keeps inheriting (agent_type null) — nothing is frozen.
  const [agentDirty, setAgentDirty] = useState(task?.config?.agent_type != null)
  // The agent and its account as one pick (`kind@slug`; the bare kind is the
  // agent's default account), which is how a task keeps them. An account
  // removed since stays picked, shown as such, until another one is.
  const [agentPick, setAgentPick] = useState<AgentType>(
    task?.config?.agent_type ?? "claude_code"
  )
  const agentType = agentPickKind(agentPick)
  // What an agent-less task launches with in this folder, resolved the way the
  // engine does it: the effective task settings' agent, else the folder's
  // default agent, each with its account — `null` when neither names one.
  // Keyed by folder, so the answer for a previous folder never stands in for
  // the current one's.
  const [inherited, setInherited] = useState<{
    folderId: number
    agent: AgentType | null
  } | null>(null)
  // Whether the selector shows any agent as picked: with none enabled and
  // available here it shows none.
  const [agentShown, setAgentShown] = useState(false)
  const [modeId, setModeId] = useState<string | null>(
    task?.config?.mode_id ?? null
  )
  const [configValues, setConfigValues] = useState<Record<string, string>>(
    task?.config?.config_values ?? {}
  )
  const [error, setError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  // An edit's selector intent (codeg#1179): untouched → the server keeps the
  // CURRENT row's tuple, whatever this (possibly stale) dialog holds; reset →
  // the folder's task settings are resolved now and saved.
  const [selectionTouched, setSelectionTouched] = useState(false)
  const [selectionReset, setSelectionReset] = useState(false)
  const touchSelection = () => {
    setSelectionTouched(true)
    setSelectionReset(false)
  }

  // A task that already has a conversation keeps its agent; its model and
  // options are the conversation's own. Fetched fresh on open — the board's
  // row may predate a pick made in the conversation since.
  const bound = task?.conversation_id != null
  const [fresh, setFresh] = useState<WorkTask | null>(null)
  const [freshFailed, setFreshFailed] = useState(false)
  useEffect(() => {
    if (task == null || task.conversation_id == null) return
    let cancelled = false
    workTaskGet(task.id)
      .then((row) => {
        if (!cancelled) setFresh(row)
      })
      .catch(() => {
        if (!cancelled) setFreshFailed(true)
      })
    return () => {
      cancelled = true
    }
  }, [task])
  // `undefined` while loading; `null` when the server did not say (older).
  const conversationSelection:
    | WorkTaskConversationSelection
    | null
    | undefined = !bound
    ? null
    : fresh != null
      ? (fresh.conversation_selection ?? null)
      : freshFailed
        ? null
        : undefined
  // A legacy task whose agent changed while bound: its next run starts a new
  // conversation with the task's own tuple, so that tuple stays editable
  // (agent still locked).
  const replacesConversation =
    conversationSelection?.replaces_conversation === true
  const selectionReadOnly = bound && !replacesConversation
  // Opened from review (a legacy mismatched-agent task, whose Return / Merge
  // start a new conversation with the task's tuple): only that tuple changes;
  // the work order is kept exactly as stored.
  const selectorOnly = task?.status === "review"

  // Saved blueprints (global). Applying one reseeds the composer via a key
  // bump — RichComposer only reads defaultText on mount.
  const [templates, setTemplates] = useState<WorkTaskTemplate[]>([])
  const [templatesOpen, setTemplatesOpen] = useState(false)
  const [templateBusy, setTemplateBusy] = useState(false)
  // The composer's mount seed. Blocks, not just text: an edited task's images
  // and pasted bytes have to come back into the box, or saving it would drop
  // them. A `key` bump remounts the box to apply a template.
  const [composerSeed, setComposerSeed] = useState(() => ({
    key: 0,
    text: task?.config?.display_text ?? seededText,
    blocks: task?.config?.prompt_blocks ?? null,
  }))
  // Mirrors the composer's attached-file count, so a brief that is only a
  // screenshot still passes the "say something" gate below.
  const [attachmentCount, setAttachmentCount] = useState(0)
  const { contentRef, onPointerDownOutside, onFocusOutside } =
    useScrollbarSafeDismiss()

  const composerRef = useRef<TaskMessageComposerHandle>(null)
  const dictation = useDictationSend()
  // This body lives as long as the dialog is open, so a new task has an id of
  // its own each time.
  const [voiceOwner] = useState(() => `task-editor:${task?.id ?? randomUUID()}`)

  useEffect(() => {
    let cancelled = false
    workTaskTemplateList()
      .then((list) => {
        if (!cancelled) setTemplates(list)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])

  const folderDefaultAgent = useMemo(() => {
    const folder = folders.find((f) => f.id === folderId)
    return storedAgentPick(
      folder?.default_agent_type,
      folder?.default_agent_instance
    )
  }, [folders, folderId])

  // Prefill the agent controls from the folder's effective settings while the
  // user hasn't touched them; follows folder switches and template resets
  // (the effect re-runs when `agentDirty` flips back to false).
  useEffect(() => {
    if (agentDirty || folderId == null) return
    let cancelled = false
    workTaskSettingsEffective(folderId)
      .then((s) => {
        if (cancelled) return
        const agent = s.default_agent_type ?? folderDefaultAgent ?? null
        setInherited({ folderId, agent })
        // Nothing to inherit: a placeholder, which a save keeps rather than
        // inherits (see `pinsShownAgent`).
        setAgentPick(agent ?? "claude_code")
        setModeId(s.mode_id ?? null)
        setConfigValues(s.config_values ?? {})
      })
      .catch(() => {
        // Never hold a create's Save forever: fall back to the folder's
        // default agent, as the engine would.
        if (!cancelled) setInherited({ folderId, agent: folderDefaultAgent })
      })
    return () => {
      cancelled = true
    }
  }, [agentDirty, folderId, folderDefaultAgent])

  const folderPath = useMemo(
    () => folders.find((f) => f.id === folderId)?.path ?? null,
    [folders, folderId]
  )

  // A task that has already minted its worktree: its folder and the branch it
  // branched from are recorded facts by then, not settings.
  const pinned = task != null && task.worktree_folder_id != null
  // A pull-request task has no branch to choose: it starts on the pull request
  // and is reviewed against that review's base ref, so a pick here would be
  // quietly ignored.
  const choosesBranch = task?.source_kind !== "forge_pr"

  const agentOptions = useAgentOptions(
    agentType,
    folderPath,
    true,
    configValues
  )
  const booleanLabels = useBooleanOptionLabels()

  // An untouched pill is saved as "inherit" only while it shows the agent that
  // inheriting launches. It can show another: the placeholder when nothing is
  // configured to inherit, or the selector's own substitute when the inherited
  // agent is disabled or unavailable here. Inheriting would then launch an
  // agent other than the one on screen, or none at all ("no agent
  // configured"), so the agent on screen is saved with the task instead. Until
  // this folder's settings have answered, the pill inherits as it always has.
  const pinsShownAgent =
    !agentDirty &&
    agentShown &&
    inherited != null &&
    inherited.folderId === folderId &&
    inherited.agent !== agentPick
  const createAwaitsSettings =
    task == null &&
    !agentDirty &&
    folderId != null &&
    (inherited == null || inherited.folderId !== folderId)
  const agentHint = !pinsShownAgent
    ? t("agentInheritedHint")
    : inherited?.agent == null
      ? t("agentNoDefaultHint")
      : t("agentInheritedUnavailableHint", {
          agent: getAgentLabel(agentPickKind(inherited.agent)),
        })

  // The captured composer + agent state as a `WorkTaskConfig` — the shared
  // payload of both the task draft and a saved template. Without `ownAgent`
  // the config inherits its agent, mode and options.
  const buildConfig = async (ownAgent: boolean): Promise<WorkTaskConfig> => {
    const displayText = (composerRef.current?.getText() ?? prompt).trim()
    // Prose + inline references + attached images, exactly as a chat send
    // composes them; the engine replays these blocks when the task launches.
    const blocks = composerRef.current?.getPromptBlocks() ?? [
      { type: "text", text: displayText },
    ]
    // Explicitly null rather than absent when nothing is picked: clearing the
    // choice has to travel, and the save replaces the stored config wholesale.
    const base_branch = baseBranch.trim() || null
    if (!ownAgent) {
      return {
        prompt_blocks: blocks,
        display_text: displayText,
        agent_type: null,
        mode_id: null,
        config_values: {},
        base_branch,
      }
    }
    const snapshot = await agentOptions.ensure()
    const { mode_id, config_values } = effectiveSelections(
      snapshot,
      modeId,
      configValues
    )
    return {
      prompt_blocks: blocks,
      display_text: displayText,
      agent_type: agentPick,
      mode_id,
      config_values,
      label_snapshot: {
        agent_label: getAgentLabel(agentType) ?? agentType,
        ...snapshotLabels(snapshot, mode_id, config_values, booleanLabels),
      },
      base_branch,
    }
  }

  const submit = async () => {
    setError(null)
    const displayText = (composerRef.current?.getText() ?? prompt).trim()
    const hasAttachments = composerRef.current?.hasAttachments() ?? false
    if (!title.trim()) return setError(t("errorTitle"))
    // A brief that is only a screenshot is still a brief.
    if (!displayText && !hasAttachments) return setError(t("errorPrompt"))
    if (folderId == null) return setError(t("errorFolder"))
    // An unsettled upload has no server-side uri yet, so the stored block would
    // carry nothing for the launch to hydrate from.
    if (composerRef.current?.hasUploadingImage()) {
      return setError(tChat("attachUploadInProgress"))
    }

    setSaving(true)
    if (selectorOnly && task != null) {
      try {
        const built = await buildConfig(true)
        const stored = task.config ?? built
        await onSubmit(
          {
            folder_id: task.folder_id,
            title: task.title,
            config: {
              ...stored,
              agent_type: built.agent_type,
              mode_id: built.mode_id,
              config_values: built.config_values,
              label_snapshot: built.label_snapshot,
            },
          },
          // Untouched → the server keeps the CURRENT tuple; either way it
          // refuses if the work order moved since this dialog opened.
          {
            selectionUntouched: !selectionTouched,
            selectionReset: false,
            selectorOnly: true,
          }
        )
      } catch (e) {
        setError(toErrorMessage(e))
      } finally {
        setSaving(false)
      }
      return
    }
    try {
      // What the selectors SHOW is what the task keeps (codeg#1179); only
      // when no agent is shown at all does the server resolve one.
      const draft: WorkTaskDraft = {
        folder_id: folderId,
        title: title.trim(),
        config: await buildConfig(
          task == null ? agentShown : agentDirty || pinsShownAgent
        ),
      }
      await onSubmit(
        draft,
        task == null
          ? undefined
          : {
              selectionUntouched: !selectionTouched && !selectionReset,
              selectionReset: selectionReset && !selectionTouched,
            }
      )
    } catch (e) {
      setError(toErrorMessage(e))
    } finally {
      setSaving(false)
    }
  }

  const applyTemplate = (tpl: WorkTaskTemplate) => {
    const cfg = tpl.config
    const text = cfg?.display_text ?? ""
    setTitle(tpl.title)
    setPrompt(text)
    setComposerSeed((s) => ({
      key: s.key + 1,
      text,
      blocks: cfg?.prompt_blocks ?? null,
    }))
    if (bound) {
      // A task with a conversation keeps its agent and the conversation's
      // selection: a template brings its work order only.
    } else if (cfg?.agent_type != null) {
      setAgentDirty(true)
      setAgentPick(cfg.agent_type)
      setModeId(cfg.mode_id ?? null)
      setConfigValues(cfg.config_values ?? {})
      touchSelection()
    } else {
      // Back to the task settings — the prefill effect reseeds from them.
      setAgentDirty(false)
      setSelectionTouched(false)
      setSelectionReset(true)
    }
    setTemplatesOpen(false)
  }

  // Saved under the current title (upsert by name) — re-saving the same title
  // updates that template instead of piling up copies.
  const saveTemplate = async () => {
    setError(null)
    const displayText = (composerRef.current?.getText() ?? prompt).trim()
    if (!title.trim()) return setError(t("errorTitle"))
    if (!displayText && !(composerRef.current?.hasAttachments() ?? false)) {
      return setError(t("errorPrompt"))
    }
    // Same gate as the save: an unsettled upload has no server-side uri, so the
    // template would be stored with an image that resolves to nothing (or, in
    // web mode, with raw base64 the strip could not remove).
    if (composerRef.current?.hasUploadingImage()) {
      return setError(tChat("attachUploadInProgress"))
    }
    setTemplateBusy(true)
    try {
      // A blueprint is global — the folder is picked at creation time — so a
      // branch name from one repository must not ride along into another,
      // where it would only fail the launch. For the same reason an untouched
      // agent stays inherited even where this folder has nothing to inherit:
      // the task created from it settles that against its own folder.
      const config = await buildConfig(agentDirty)
      delete config.base_branch
      await workTaskTemplateSave({
        name: title.trim(),
        title: title.trim(),
        config,
      })
      setTemplates(await workTaskTemplateList())
    } catch (e) {
      setError(toErrorMessage(e))
    } finally {
      setTemplateBusy(false)
    }
  }

  const deleteTemplate = async (id: number) => {
    try {
      await workTaskTemplateDelete(id)
      setTemplates((prev) => prev.filter((tpl) => tpl.id !== id))
    } catch (e) {
      setError(toErrorMessage(e))
    }
  }

  return (
    <>
      <DialogHeader className="shrink-0 border-b border-border px-4 py-3">
        <DialogTitle className="text-base">
          {task ? t("editorTitleEdit") : t("editorTitleNew")}
        </DialogTitle>
      </DialogHeader>

      <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-4 py-3">
        {selectorOnly ? (
          <p className="text-xs text-muted-foreground" role="note">
            {t("selectorOnlyHint")}
          </p>
        ) : null}
        <input
          value={title}
          disabled={selectorOnly}
          onChange={(e) => setTitle(e.target.value)}
          placeholder={t("titlePlaceholder")}
          aria-label={t("titleLabel")}
          className="w-full bg-transparent text-lg font-semibold tracking-tight outline-none placeholder:font-normal placeholder:text-muted-foreground/50"
        />

        {/* Agent pill above the composer, as in the automation editor. While
            untouched it mirrors the folder's effective task settings. */}
        <div className="flex flex-wrap items-center gap-2">
          <AgentSelector
            defaultAgentType={agentType}
            // A task with a conversation keeps its agent (the server rejects
            // a change too).
            disabled={bound}
            onSelect={(a) => {
              setAgentDirty(true)
              // Another agent starts on its default account.
              if (a !== agentType) setAgentPick(a)
              setModeId(null)
              setConfigValues({})
              touchSelection()
            }}
            // A system substitution (agent unavailable) must not count as a
            // user override choice. The mode and options loaded for the agent
            // it replaces are not the substitute's, though, and a substitute
            // on an untouched pill is saved with the task.
            onFallback={(a) => {
              setAgentPick(a)
              setModeId(null)
              setConfigValues({})
            }}
            onAgentsLoaded={(agents) =>
              setAgentShown(agents.some((a) => a.enabled && a.available))
            }
          />
          {/* A conversation keeps its account as it does its selection: named
              with that below. */}
          {agentShown && !selectionReadOnly ? (
            <AgentInstanceSelect
              kind={agentType}
              value={agentPick}
              onChange={(next) => {
                setAgentDirty(true)
                setAgentPick(next)
                touchSelection()
              }}
              className="w-auto max-w-56"
            />
          ) : null}
          {bound ? (
            <span className="text-xs text-muted-foreground">
              {t("agentLockedHint")}
            </span>
          ) : agentDirty ? (
            <button
              type="button"
              onClick={() => {
                setAgentDirty(false)
                setSelectionTouched(false)
                setSelectionReset(true)
              }}
              className="text-xs text-muted-foreground underline-offset-2 transition-colors hover:text-foreground hover:underline"
            >
              {t("agentOverrideReset")}
            </button>
          ) : (
            <span className="text-xs text-muted-foreground">{agentHint}</span>
          )}
        </div>
        {bound && replacesConversation ? (
          <p className="text-xs text-muted-foreground" role="note">
            {t("conversationSelectionReplaced")}
          </p>
        ) : null}

        {/* The conversation composer, whole: `@` references, `/` commands, the
            "+" shortcuts menu and image attachments, with the ACP-probed
            mode/model bar sharing its bottom row. Keyed by the template seed —
            applying a blueprint replaces the draft, attachments included. */}
        <TaskMessageComposer
          key={composerSeed.key}
          ref={composerRef}
          agentType={agentType}
          folderPath={folderPath}
          voiceOwner={voiceOwner}
          defaultText={composerSeed.text}
          defaultBlocks={composerSeed.blocks}
          placeholder={t("promptPlaceholder")}
          ariaLabel={t("promptLabel")}
          onChange={setPrompt}
          onAttachmentsChange={setAttachmentCount}
          onDictation={dictation.onDictation}
          editorClassName="max-h-[14rem] min-h-[6rem]"
          // The bar below probes with these; so must the composer, or the two
          // stop sharing one probe and the agent is spawned twice.
          probeConfigValues={configValues}
          bottomBarExtra={
            selectionReadOnly ? undefined : (
              <AgentConfigSection
                agentType={agentOptions.snapshotAgentType}
                snapshot={agentOptions.snapshot}
                loading={agentOptions.loading}
                stale={!agentOptions.current}
                error={agentOptions.error}
                onReload={agentOptions.reload}
                modeId={modeId}
                configValues={configValues}
                layout="inline"
                onModeChange={(m) => {
                  setAgentDirty(true)
                  setModeId(m)
                  touchSelection()
                }}
                onConfigChange={(optionId, valueId) => {
                  setAgentDirty(true)
                  touchSelection()
                  setConfigValues((prev) => {
                    const next = { ...prev }
                    if (valueId === null) delete next[optionId]
                    else next[optionId] = valueId
                    return next
                  })
                }}
              />
            )
          }
        />

        {task != null && selectionReadOnly ? (
          <TaskConversationSelection
            taskId={task.id}
            selection={conversationSelection}
            configOptions={agentOptions.snapshot?.config_options ?? null}
            settling={taskConversationSettling(fresh ?? task)}
            onOpened={onCancel}
          />
        ) : null}

        {/* Target — which project board the task lives on, and which branch of
            it the task is for. */}
        <div className="flex flex-col gap-2">
          <h3 className="text-[0.6875rem] font-medium uppercase tracking-wide text-muted-foreground">
            {t("sectionTarget")}
          </h3>
          <div className="flex flex-wrap items-center gap-2">
            <FolderSelect
              variant="field"
              folders={projectFolders}
              value={folderId}
              // A branch belongs to a specific repository, so switching folders
              // drops the previous folder's pick rather than saving it against
              // the new one. In the handler, not a folderId effect, so the
              // initial state never wipes an edited task's branch.
              onChange={(id) => {
                setFolderId(id)
                setBaseBranch("")
              }}
              placeholder={t("folderPlaceholder")}
              // A task that already ran is pinned to its folder (its worktree
              // lives there) — the backend rejects a move too.
              disabled={pinned}
            />
            {choosesBranch ? (
              <BranchPicker
                folderPath={folderPath}
                // Read-only, so it can show the branch the task actually
                // branched from; the moment it is editable again it shows the
                // request, because that is what a save would write back.
                value={pinned ? (task?.base_branch ?? baseBranch) : baseBranch}
                onChange={(b) => setBaseBranch(b)}
                // No pick means the project folder's checkout when the task
                // starts, i.e. HEAD, so the picker says HEAD and names the
                // branch it is on right now.
                defaultFollowsHead
                defaultLabel={t("baseBranchDefault")}
                title={t("baseBranch")}
                // The base is recorded when the worktree is minted, and every
                // later decision (merge, delivery, diff) reads THAT — so once
                // a task has run, its branch is history, not a setting.
                disabled={folderId == null || pinned}
                // The merge lands into the project checkout, which can only be
                // on a local branch.
                allowRemote={false}
              />
            ) : null}
          </div>
          {choosesBranch ? (
            <p className="text-xs text-muted-foreground">
              {t("baseBranchHint")}
            </p>
          ) : null}
        </div>

        {error ? (
          <p className="text-sm text-destructive" role="alert">
            {error}
          </p>
        ) : null}
      </div>

      <div className="flex shrink-0 items-center justify-between gap-2 border-t border-border px-4 py-3">
        <Popover open={templatesOpen} onOpenChange={setTemplatesOpen}>
          <PopoverTrigger asChild>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="gap-1.5 text-xs text-muted-foreground"
            >
              <LayoutTemplate className="size-3.5" aria-hidden="true" />
              {t("templates")}
            </Button>
          </PopoverTrigger>
          <PopoverContent
            ref={contentRef}
            align="start"
            side="top"
            className="w-72 p-2"
            onPointerDownOutside={onPointerDownOutside}
            onFocusOutside={onFocusOutside}
          >
            <div className="flex max-h-64 flex-col gap-0.5 overflow-y-auto">
              {templates.length === 0 ? (
                <p className="px-2 py-1.5 text-xs text-muted-foreground">
                  {t("templatesEmpty")}
                </p>
              ) : (
                templates.map((tpl) => (
                  <div key={tpl.id} className="group flex items-center gap-1">
                    {/* px-2 + gap-1.5 + a size-3.5 glyph puts this row's icon
                        and text on exactly the same two x positions as the
                        save entry below the divider. */}
                    <button
                      type="button"
                      onClick={() => applyTemplate(tpl)}
                      className="flex min-w-0 flex-1 items-start gap-1.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-accent"
                    >
                      <LayoutTemplate
                        className="mt-[3px] size-3.5 shrink-0 text-muted-foreground"
                        aria-hidden="true"
                      />
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate text-sm">{tpl.name}</span>
                        {tpl.config?.display_text ? (
                          <span className="truncate text-xs text-muted-foreground">
                            {tpl.config.display_text}
                          </span>
                        ) : null}
                      </span>
                    </button>
                    <Button
                      type="button"
                      variant="ghost"
                      size="icon"
                      className="size-7 shrink-0 text-muted-foreground opacity-0 transition-opacity focus-visible:opacity-100 group-hover:opacity-100"
                      onClick={() => void deleteTemplate(tpl.id)}
                      aria-label={t("templateDelete")}
                      title={t("templateDelete")}
                    >
                      <Trash2 className="size-3.5" aria-hidden="true" />
                    </Button>
                  </div>
                ))
              )}
            </div>
            {/* pt-2 matches the popover's own p-2 below the button, so it sits
                the same distance from the divider as from the bottom edge;
                mt-2 mirrors that above the divider. */}
            <div className="mt-2 border-t border-border pt-2">
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="w-full justify-start gap-1.5 px-2 text-xs"
                disabled={
                  templateBusy ||
                  !title.trim() ||
                  (!prompt.trim() &&
                    attachmentCount === 0 &&
                    !dictation.dictating)
                }
                onClick={() => dictation.send(() => void saveTemplate())}
              >
                <BookmarkPlus className="size-3.5" aria-hidden="true" />
                {t("templateSaveCurrent")}
              </Button>
            </div>
          </PopoverContent>
        </Popover>

        <div className="flex gap-2">
          <Button
            type="button"
            variant="ghost"
            onClick={onCancel}
            disabled={saving}
          >
            {t("cancel")}
          </Button>
          <Button
            type="button"
            onClick={() => dictation.send(() => void submit())}
            // A create saves what the selectors show, so it waits until they
            // show this folder's settings (the probe is awaited at save).
            disabled={saving || createAwaitsSettings}
          >
            {t("save")}
          </Button>
        </div>
      </div>
    </>
  )
}
