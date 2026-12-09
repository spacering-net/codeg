"use client"

import { useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import { Loader2, RefreshCw, Settings2 } from "lucide-react"
import {
  getPrTextSettings,
  openSettingsWindow,
  workTaskDeliverPr,
  workTaskSettingsEffective,
  workTaskUncommittedFiles,
} from "@/lib/api"
import { getAgentLabel } from "@/lib/custom-agents"
import { usePrTextGeneration } from "@/hooks/use-pr-text-generation"
import { CommitMessageGenerateButton } from "@/components/layout/commit-message-generate-button"
import { PrTextSettingsDialog } from "@/components/layout/commit-message-settings-dialog"
import { Textarea } from "@/components/ui/textarea"
import { prBodyPreview } from "./pr-body-preview"
import { toErrorMessage } from "@/lib/app-error"
import { useFreshFolderForgeRemote } from "@/lib/forge-provider-cache"
import { sourceItems } from "@/lib/forge-source-items"
import { Button } from "@/components/ui/button"
import { Checkbox } from "@/components/ui/checkbox"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import {
  deliversIntoOpenPr,
  isWorktreeGone,
  mustDeliverToPr,
  usesMergeRequests,
} from "./task-acceptance"
import type {
  AgentType,
  PrTextNote,
  WorkTask,
  WorkTaskUncommittedFile,
} from "@/lib/types"
import { ThreadCommentSection, useThreadComment } from "./task-thread-comment"
import {
  DeliverRemoteBlocked,
  sameRemoteProblem,
  useRemoteProblemDescription,
  type DeliverRemoteProblem,
} from "./task-deliver-pr-remote-blocked"

interface TaskDeliverPrDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  task: WorkTask | null
  /** Deliver only the run this was opened on: a task sent back and reviewed
   *  again since is refused. Unset: the run in review when it is sent. */
  expectRunSeq?: number
}

/**
 * Accept a reviewed task by delivering it to a forge. Three shapes, because
 * what "deliver" means depends on where the task stands:
 *
 * - a task with no pull request yet — an ISSUE's, which links and closes the
 *   issue, or an ordinary one, on the repository its project's `origin` names
 *   — publishes its own branch and opens (or adopts) the pull request that
 *   carries it: the title and the draft flag are the decisions it takes;
 * - a PULL REQUEST's task pushes back onto that pull request's own branch;
 * - a task an earlier delivery opened a pull request for, and that stayed in
 *   review after it, pushes its new round into that same pull request.
 *
 * The last two create nothing, so there is nothing to name: the dialog says
 * where the commits are about to go and asks for a confirmation. Everything
 * else — which repository, which account, which base branch, the body with
 * its closing keyword — is derived by the backend, so nothing typed in this
 * dialog can point the push somewhere else.
 *
 * Every shape asks whether the delivery FINISHES the task (it does unless the
 * user says otherwise). One that does not keeps the task in review with the
 * pull request recorded — for another round on the same branch once its
 * review comes back — and keeps its checkout for that round. Only a delivery
 * that finishes the task asks what the other two acceptances ask: what
 * happens to the worktree it ran in. Delivering publishes the commits first,
 * so the worktree — and the local branch that goes with it — is as expendable
 * there as after a merge. It is still a choice rather than a consequence,
 * because the review it just fed is open and a second round on this branch is
 * a normal next step.
 *
 * A task made from several related issues opens ONE pull request for all of
 * them, and its first delivery asks which of them it closes: the agent's reply
 * says, issue by issue, whether each report held up, and an issue the work did
 * not resolve is referenced instead of closed. That answer is fixed from then
 * on (the backend refuses a different one), so once the task has it the list
 * only shows here — every later pull request the task opens closes the same
 * issues.
 *
 * The agent is told to commit its work, but nothing makes it — and unlike a
 * merge, a delivery runs no agent that could commit the leftovers. So the
 * dialog reads what the worktree still holds uncommitted when it opens and,
 * when that is anything, lists it and asks for a commit message (the task
 * title to begin with): the backend commits those files onto the task branch
 * and pushes that commit. No message, no commit — the backend refuses a dirty
 * worktree then, so nothing the user was not shown can be published.
 *
 * Like the complete dialog and unlike the merge dialog, this settles
 * synchronously: no agent runs, so the command returns once the task has
 * settled, and a failure belongs here rather than on the card.
 *
 * A delivery that opens a pull request also takes its description. The ✨
 * by the title has an agent write both from everything codeg holds about the
 * task (`work_task::pr_text`); the result only fills these fields — what is
 * delivered is what they hold when the user delivers, followed by the
 * references and the provenance line codeg writes itself (previewed below
 * the description). What the fields hold is kept per task and run for this
 * page's life, so closing the dialog does not throw a generated text away.
 */

/** Title and description per `task id:run`, for this page's life. */
const prTextKept = new Map<string, { title: string; body: string }>()

const keptKey = (task: WorkTask) => `${task.id}:${task.run_seq}`

export function resetPrTextKeptForTests() {
  prTextKept.clear()
}
export function TaskDeliverPrDialog({
  open,
  onOpenChange,
  task,
  expectRunSeq,
}: TaskDeliverPrDialogProps) {
  const t = useTranslations("Tasks")
  const problemDescription = useRemoteProblemDescription()
  const tp = useTranslations("PrTextGeneration")
  const [title, setTitle] = useState("")
  const [body, setBody] = useState("")
  // Who wrote what the fields hold, and what the context left out — shown
  // under them until the user edits.
  const [generatedBy, setGeneratedBy] = useState<AgentType | null>(null)
  const [notes, setNotes] = useState<PrTextNote[]>([])
  // A generation asked for over edits, waiting for the user to confirm it may
  // replace them.
  const [confirmReplace, setConfirmReplace] = useState(false)
  // What the fields held when last filled — seeded or generated: whether the
  // user edited since.
  const [pristine, setPristine] = useState({ title: "", body: "" })
  // The worktree's leftovers have been read (or the read gave up): what an
  // automatic generation waits for, so it covers them.
  // Both answers are bound to the open they were read for, by task and run
  // (`keptKey`). Whether the settings want a generation is checked through
  // `autoArmed`, cleared synchronously as a dialog opens, so the render a
  // reopen makes with the previous open's state cannot act on it; whether
  // the leftovers are known is state, set with the leftovers themselves.
  const [leftoversReadFor, setLeftoversReadFor] = useState<string | null>(null)
  const [autoGenerateFor, setAutoGenerateFor] = useState<string | null>(null)
  const autoArmed = useRef<string | null>(null)
  // The open (by key) an automatic generation already started for.
  const autoStartedFor = useRef<string | null>(null)
  const prText = usePrTextGeneration(task?.id ?? null, open)
  const [draft, setDraft] = useState(false)
  // Finishing the task is what a delivery has always done, so it stays the
  // answer until the user changes it.
  const [markDone, setMarkDone] = useState(true)
  // Off until the folder's default has been read: the seed below is one await
  // away, and a submit that beats it must not delete a worktree on the
  // strength of a value nobody chose — including the value the LAST task
  // opened in this dialog resolved to.
  const [deleteWorktree, setDeleteWorktree] = useState(false)
  // Whether the box has been touched since this open. The seed is async, so
  // without this a user who clears the box inside that window has the folder
  // default land on top of the choice they just made — on the one control
  // here that destroys something.
  const worktreeChoiceMade = useRef(false)
  const [submitting, setSubmitting] = useState(false)
  // What the worktree holds uncommitted, read when the dialog opens. `null`
  // until (and unless) that read answers: a failed read sends no commit
  // message, and the backend refuses the dirty worktree it could not show.
  const [leftovers, setLeftovers] = useState<WorkTaskUncommittedFile[] | null>(
    null
  )
  const [commitMessage, setCommitMessage] = useState("")
  const comment = useThreadComment(task, open)
  // A task of several issues: which ones the pull request closes.
  const items =
    task?.source_kind === "forge_issue" && task.source_meta != null
      ? sourceItems(task.source_meta)
      : []
  const several = items.length > 1
  const fixedCloses = several ? (task?.source_meta?.pr_closes ?? null) : null
  const [closes, setCloses] = useState<ReadonlySet<number>>(() => new Set())
  // The board only offers delivery while the worktree is there, so this is
  // normally true — it guards the stale card, keeping the request honest
  // rather than asking the backend to remove something already gone.
  const hasWorktree = task != null && !isWorktreeGone(task)
  // An ordinary task not delivered yet goes to its project's `origin`, which
  // the backend reads when the delivery runs — so this dialog reads it fresh
  // too, names what it read, and sends nothing until it has an answer that is
  // a forge codeg can deliver to. A remembered answer could name one
  // repository while the push went to another.
  const firstLocal =
    task != null && task.source_kind == null && task.delivery == null
  // Bumped by "check again" — and by coming back to the window, which is
  // where a user returns after adding the `origin` or the host's account.
  const [remoteAttempt, setRemoteAttempt] = useState(0)
  const fresh = useFreshFolderForgeRemote(
    open && firstLocal ? task.folder_id : null,
    remoteAttempt
  )
  const freshRemote = fresh.status === "ready" ? fresh.remote : null
  const remoteBlocked = firstLocal && freshRemote?.supported !== true
  // Settled on a remote it cannot deliver to: the dialog shows only what is
  // wrong and the way out — no form, nothing to send — until a check passes.
  const settledProblem: DeliverRemoteProblem | null = !remoteBlocked
    ? null
    : fresh.status === "failed"
      ? { kind: "failed" }
      : fresh.status !== "ready"
        ? null
        : fresh.remote == null
          ? { kind: "missing" }
          : { kind: "unsupported", host: fresh.remote.server_host }
  const remoteStuck = settledProblem != null
  // The problem on screen stays while "check again" reads, so the panel does
  // not blink back to the loading state; it goes with the dialog, the task,
  // or a check that passed.
  const [shown, setShown] = useState<{
    folderId: number
    problem: DeliverRemoteProblem
  } | null>(null)
  if (settledProblem && task) {
    if (
      shown?.folderId !== task.folder_id ||
      !sameRemoteProblem(shown.problem, settledProblem)
    ) {
      setShown({ folderId: task.folder_id, problem: settledProblem })
    }
  } else if (shown && (!open || !remoteBlocked)) {
    setShown(null)
  }
  const remoteProblem =
    settledProblem ??
    (shown && task && shown.folderId === task.folder_id ? shown.problem : null)
  const remoteView: "form" | "loading" | "blocked" = !remoteBlocked
    ? "form"
    : remoteProblem
      ? "blocked"
      : "loading"
  const rechecking = remoteView === "blocked" && fresh.status === "loading"
  useEffect(() => {
    if (!open || !remoteStuck) return
    const recheck = () => setRemoteAttempt((n) => n + 1)
    window.addEventListener("focus", recheck)
    return () => window.removeEventListener("focus", recheck)
  }, [open, remoteStuck])

  useEffect(() => {
    if (!open || !task) return
    /* eslint-disable react-hooks/set-state-in-effect */
    setSubmitting(false)
    setDraft(false)
    setMarkDone(true)
    const kept = prTextKept.get(keptKey(task))
    setTitle(kept?.title ?? task.title)
    setBody(kept?.body ?? "")
    setPristine({ title: kept?.title ?? task.title, body: kept?.body ?? "" })
    setGeneratedBy(null)
    setNotes([])
    setConfirmReplace(false)
    const key = keptKey(task)
    autoArmed.current = null
    autoStartedFor.current = null
    setAutoGenerateFor(null)
    setLeftoversReadFor(isWorktreeGone(task) ? key : null)
    setDeleteWorktree(false)
    setLeftovers(null)
    setCommitMessage(task.title)
    // The fixed list when there is one, otherwise every issue ticked.
    setCloses(
      new Set(
        task.source_meta?.pr_closes ??
          (task.source_meta ? sourceItems(task.source_meta) : []).map(
            (item) => item.number
          )
      )
    )
    worktreeChoiceMade.current = false
    // Same seed as the merge and complete dialogs: the folder's
    // worktree-cleanup default, and `true` when it cannot be read (which is
    // what those two fall back to as well). It lands only on a box the user
    // has not answered yet — a default arriving late is still a default.
    let cancelled = false
    const seed = (value: boolean) => {
      if (cancelled || worktreeChoiceMade.current) return
      setDeleteWorktree(value)
    }
    workTaskSettingsEffective(task.folder_id)
      .then((s) => seed(s.delete_worktree_default))
      .catch(() => seed(true))
    if (!isWorktreeGone(task)) {
      // The files and "they are known" land in one update, so no render
      // can see the second without the first.
      workTaskUncommittedFiles(task.id)
        .then((files) => {
          if (cancelled) return
          setLeftovers(files)
          setLeftoversReadFor(key)
        })
        .catch(() => {
          if (!cancelled) setLeftoversReadFor(key)
        })
    }
    // Whether this project writes the description as the dialog opens: its
    // own pull request text settings, else the global ones. Read lazily and
    // tolerantly — a read that fails just leaves it to the button.
    if (!kept && !mustDeliverToPr(task) && !deliversIntoOpenPr(task)) {
      Promise.resolve()
        .then(() => getPrTextSettings(task.folder_id))
        .then((own) => own ?? getPrTextSettings(null))
        .then((settings) => {
          if (cancelled || !settings?.auto_generate) return
          autoArmed.current = key
          setAutoGenerateFor(key)
        })
        .catch(() => {})
    }
    return () => {
      cancelled = true
    }
    /* eslint-enable react-hooks/set-state-in-effect */
  }, [open, task])

  const pushBack = task != null && mustDeliverToPr(task)
  // Into the pull request an earlier delivery opened: nothing to name either.
  const intoOpen = task != null && deliversIntoOpenPr(task)
  const opensOne = !pushBack && !intoOpen
  // GitLab's word for the same thing. Only the wording differs — every step
  // below is the same push and the same lookup.
  const mr = usesMergeRequests(task, freshRemote?.provider)
  // The worktree goes only with a delivery that finishes the task: one kept
  // in review runs its next round right there.
  const cleanup = hasWorktree && markDone && deleteWorktree
  // Chosen here only before the task's first delivery fixed it, and only by a
  // delivery that opens the pull request.
  const closesEditable = several && fixedCloses == null && opensOne
  // The agent left work uncommitted: this delivery commits it first.
  const commits = leftovers != null && leftovers.length > 0
  const messageMissing = commits && commitMessage.trim() === ""
  const pickedCloses = items
    .map((item) => item.number)
    .filter((n) => closes.has(n))

  // Keep what the fields hold for this task's run, so a reopen finds it.
  const keep = (nextTitle: string, nextBody: string) => {
    if (task && opensOne) {
      prTextKept.set(keptKey(task), { title: nextTitle, body: nextBody })
    }
  }
  const edited = title !== pristine.title || body !== pristine.body

  const runGeneration = async () => {
    if (!task) return
    setConfirmReplace(false)
    const result = await prText.generate({
      expectRunSeq: task.run_seq,
      closes: closesEditable ? pickedCloses : null,
      includeUncommitted: commits,
      draft,
      title,
      body,
    })
    if (!result) return
    setTitle(result.title)
    setBody(result.body)
    setPristine({ title: result.title, body: result.body })
    setGeneratedBy(result.agent_type)
    setNotes(result.notes)
    keep(result.title, result.body)
  }
  const askGeneration = () => {
    if (edited && (body.trim() !== "" || title.trim() !== "")) {
      setConfirmReplace(true)
      return
    }
    void runGeneration()
  }

  // The settings' "write one as the dialog opens": once per open, after the
  // leftovers are known, for an empty description nobody has touched — and
  // only on answers read for THIS task's run.
  const openKey = task ? keptKey(task) : null
  useEffect(() => {
    if (
      !open ||
      openKey == null ||
      !opensOne ||
      autoArmed.current !== openKey ||
      leftoversReadFor !== openKey ||
      remoteBlocked ||
      autoStartedFor.current === openKey ||
      submitting ||
      body.trim() !== "" ||
      edited
    ) {
      return
    }
    autoStartedFor.current = openKey
    void runGeneration()
    // Fires on what makes it due, not on every keystroke it reads.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    open,
    openKey,
    opensOne,
    autoGenerateFor,
    leftoversReadFor,
    remoteBlocked,
  ])

  const submit = async () => {
    if (!task || remoteBlocked || messageMissing) return
    setSubmitting(true)
    try {
      // A push into an existing pull request creates nothing, so it carries
      // neither title nor draft.
      // The closing list only travels when this delivery is the one that
      // fixes it — every other call is exactly what it always was.
      // The comment's answer first: a delivery that finishes the task is what
      // posts it, and it reads the answer from the task when it does.
      await comment.persist()
      prText.stop()
      // Optional trailing arguments, sent only when they apply. The
      // description only travels with a delivery that opens a pull request,
      // and only when there is one: a blank one is the fixed body.
      const description = opensOne ? body.trim() : ""
      const extra: [number[]?, string?, number?, string?] = [
        closesEditable ? pickedCloses : undefined,
        commits ? commitMessage.trim() : undefined,
        expectRunSeq,
        description === "" ? undefined : description,
      ]
      while (extra.length > 0 && extra[extra.length - 1] === undefined) {
        extra.pop()
      }
      const url = !opensOne
        ? await workTaskDeliverPr(
            task.id,
            null,
            false,
            cleanup,
            markDone,
            ...extra
          )
        : await workTaskDeliverPr(
            task.id,
            title.trim() || null,
            draft,
            cleanup,
            markDone,
            ...extra
          )
      prTextKept.delete(keptKey(task))
      onOpenChange(false)
      const done = pushBack
        ? mr
          ? t("deliverPrBackDoneMr")
          : t("deliverPrBackDone")
        : intoOpen
          ? mr
            ? t("deliverPrUpdateDoneMr")
            : t("deliverPrUpdateDone")
          : mr
            ? t("deliverPrDoneMr")
            : t("deliverPrDone")
      toast.success(done, {
        action: {
          label: t("deliverPrOpen"),
          onClick: () => window.open(url, "_blank", "noopener,noreferrer"),
        },
      })
    } catch (e) {
      toast.error(toErrorMessage(e))
      setSubmitting(false)
    }
  }

  const repo =
    task?.source_meta?.owner_repo ??
    task?.delivery?.owner_repo ??
    freshRemote?.owner_repo ??
    ""
  const base = task?.base_branch ?? ""
  // As a string: a message placeholder would otherwise be number-formatted,
  // and "#1,234" is not a pull request number anyone recognizes.
  const number = String(task?.source_meta?.number ?? "")
  const branch = task?.source_meta?.head_ref ?? ""
  const workBranch = task?.work_branch ?? ""
  const fromIssue = task?.source_kind === "forge_issue"

  const heading = pushBack
    ? mr
      ? t("deliverPrBackTitleMr")
      : t("deliverPrBackTitle")
    : intoOpen
      ? mr
        ? t("deliverPrUpdateTitleMr")
        : t("deliverPrUpdateTitle")
      : mr
        ? t("deliverPrTitleMr")
        : t("deliverPrTitle")
  const description = pushBack
    ? mr
      ? t("deliverPrBackDescriptionMr", { repo, number, branch })
      : t("deliverPrBackDescription", { repo, number, branch })
    : intoOpen
      ? mr
        ? t("deliverPrUpdateDescriptionMr", { repo, branch: workBranch })
        : t("deliverPrUpdateDescription", { repo, branch: workBranch })
      : fromIssue && several
        ? mr
          ? t("deliverPrDescriptionIssuesMr", { repo, base })
          : t("deliverPrDescriptionIssues", { repo, base })
        : fromIssue
          ? mr
            ? t("deliverPrDescriptionMr", { repo, base })
            : t("deliverPrDescription", { repo, base })
          : remoteView === "blocked" && remoteProblem
            ? problemDescription(remoteProblem)
            : remoteView === "loading"
              ? t("deliverPrRemoteLoading")
              : mr
                ? t("deliverPrDescriptionLocalMr", { repo, base })
                : t("deliverPrDescriptionLocal", { repo, base })

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className={
          remoteView !== "form"
            ? "sm:max-w-[34rem]"
            : opensOne
              ? "sm:max-w-[40rem]"
              : comment.applies
                ? "sm:max-w-[34rem]"
                : "sm:max-w-[30rem]"
        }
      >
        <DialogHeader>
          <DialogTitle>{heading}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>

        {remoteView === "form" ? (
          <>
            <div className="flex flex-col gap-3">
              {opensOne ? (
                <>
                  <div className="flex flex-col gap-1.5">
                    <div className="flex items-center justify-between gap-2">
                      <Label
                        htmlFor="deliver-pr-title"
                        className="text-sm font-normal"
                      >
                        {t(
                          mr ? "deliverPrTitleLabelMr" : "deliverPrTitleLabel"
                        )}
                      </Label>
                      <div className="flex items-center gap-0.5">
                        <CommitMessageGenerateButton
                          generating={prText.generating}
                          elapsedSeconds={prText.elapsedSeconds}
                          disabledReason={submitting ? tp("unavailable") : null}
                          onGenerate={askGeneration}
                          onStop={prText.stop}
                          generateLabel={tp(mr ? "generateMr" : "generate")}
                          stopLabel={tp("stop", {
                            seconds: prText.elapsedSeconds,
                          })}
                          className="size-7"
                        />
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          className="size-7"
                          title={tp("settings")}
                          aria-label={tp("settings")}
                          onClick={() => prText.setSettingsOpen(true)}
                        >
                          <Settings2 className="size-3.5" />
                        </Button>
                      </div>
                    </div>
                    <Input
                      id="deliver-pr-title"
                      value={title}
                      onChange={(e) => {
                        setTitle(e.target.value)
                        keep(e.target.value, body)
                      }}
                      disabled={submitting}
                      readOnly={prText.generating}
                    />
                  </div>
                  <div className="flex flex-col gap-1.5">
                    <Label
                      htmlFor="deliver-pr-body"
                      className="text-sm font-normal"
                    >
                      {t(mr ? "deliverPrBodyLabelMr" : "deliverPrBodyLabel")}
                    </Label>
                    <Textarea
                      id="deliver-pr-body"
                      dir="auto"
                      value={body}
                      onChange={(e) => {
                        setBody(e.target.value)
                        keep(title, e.target.value)
                      }}
                      placeholder={t("deliverPrBodyPlaceholder")}
                      disabled={submitting}
                      readOnly={prText.generating}
                      className="field-scrollbar max-h-72 min-h-32 text-sm"
                    />
                    {confirmReplace ? (
                      <div
                        className="flex items-center justify-between gap-2 rounded-md border px-2.5 py-1.5 text-xs"
                        role="alert"
                      >
                        <span>{tp("replaceConfirm")}</span>
                        <span className="flex shrink-0 gap-1">
                          <Button
                            type="button"
                            size="sm"
                            variant="ghost"
                            className="h-6 px-2 text-xs"
                            onClick={() => setConfirmReplace(false)}
                          >
                            {t("cancel")}
                          </Button>
                          <Button
                            type="button"
                            size="sm"
                            className="h-6 px-2 text-xs"
                            onClick={() => void runGeneration()}
                          >
                            {tp("replace")}
                          </Button>
                        </span>
                      </div>
                    ) : null}
                    {generatedBy && !edited ? (
                      <p className="text-xs text-muted-foreground">
                        {tp("generatedBy", {
                          agent: getAgentLabel(generatedBy),
                        })}
                        {notes.map((note) => (
                          <span key={note}>
                            {" · "}
                            {tp(`notes.${note}`)}
                          </span>
                        ))}
                      </p>
                    ) : null}
                    <details className="text-xs">
                      <summary className="cursor-pointer text-muted-foreground select-none">
                        {t(
                          mr ? "deliverPrBodyPreviewMr" : "deliverPrBodyPreview"
                        )}
                      </summary>
                      <pre className="mt-1.5 max-h-48 overflow-y-auto rounded-md bg-muted/50 px-2.5 py-2 font-mono text-xs whitespace-pre-wrap">
                        {task
                          ? prBodyPreview({
                              description: body,
                              taskId: task.id,
                              issues: fromIssue
                                ? items.map(({ number, url }) => ({
                                    number,
                                    url,
                                  }))
                                : null,
                              closes: several
                                ? new Set(fixedCloses ?? pickedCloses)
                                : new Set(items.map((item) => item.number)),
                              source: task.ext_source ?? null,
                            })
                          : null}
                      </pre>
                    </details>
                  </div>
                  <Label className="text-sm font-normal">
                    <Checkbox
                      checked={draft}
                      onCheckedChange={(v) => setDraft(v === true)}
                      disabled={submitting}
                    />
                    {t("deliverPrDraft")}
                  </Label>
                </>
              ) : null}
              {several ? (
                <fieldset className="flex min-w-0 flex-col gap-1.5">
                  <legend className="mb-1.5 text-sm">
                    {t("deliverPrClosesLabel")}
                  </legend>
                  <div className="flex max-h-40 flex-col gap-1.5 overflow-y-auto">
                    {items.map((item) => (
                      <Label
                        key={item.number}
                        className="min-w-0 text-sm font-normal"
                      >
                        <Checkbox
                          checked={closes.has(item.number)}
                          onCheckedChange={(v) =>
                            setCloses((held) => {
                              const next = new Set(held)
                              if (v === true) next.add(item.number)
                              else next.delete(item.number)
                              return next
                            })
                          }
                          disabled={submitting || !closesEditable}
                        />
                        <span className="shrink-0 font-mono text-xs text-muted-foreground">
                          #{item.number}
                        </span>
                        <span className="min-w-0 truncate" title={item.title}>
                          {item.title}
                        </span>
                      </Label>
                    ))}
                  </div>
                  <p className="text-xs text-muted-foreground">
                    {closesEditable
                      ? t("deliverPrClosesHint")
                      : t(
                          mr ? "deliverPrClosesFixedMr" : "deliverPrClosesFixed"
                        )}
                  </p>
                </fieldset>
              ) : null}
              <div className="flex flex-col gap-2">
                <Label className="text-sm font-normal">
                  <Checkbox
                    checked={markDone}
                    onCheckedChange={(v) => setMarkDone(v === true)}
                    disabled={submitting}
                  />
                  {t(pushBack ? "deliverPrBackMarkDone" : "deliverPrMarkDone")}
                </Label>
                {/* Depends on the box above, and reads that way: indented under
                it, and greyed out with it — a task kept in review keeps the
                checkout its next round runs in. Unticking above remembers the
                answer here for when it is ticked again. */}
                {hasWorktree ? (
                  <div
                    className="group pl-6"
                    data-disabled={markDone ? undefined : "true"}
                  >
                    <Label className="text-sm font-normal">
                      <Checkbox
                        checked={markDone && deleteWorktree}
                        onCheckedChange={(v) => {
                          worktreeChoiceMade.current = true
                          setDeleteWorktree(v === true)
                        }}
                        disabled={submitting || !markDone}
                      />
                      {t(
                        pushBack
                          ? "deliverPrBackDeleteWorktree"
                          : "deliverPrDeleteWorktree"
                      )}
                    </Label>
                  </div>
                ) : null}
                {markDone ? null : (
                  <p className="text-xs text-muted-foreground">
                    {t(
                      mr ? "deliverPrKeepOpenHintMr" : "deliverPrKeepOpenHint"
                    )}
                  </p>
                )}
              </div>
              {commits ? (
                <div className="flex flex-col gap-2 rounded-md border px-3 py-2.5">
                  <p className="text-sm">
                    {t("deliverPrUncommitted", {
                      count: leftovers.length,
                      branch: workBranch,
                    })}
                  </p>
                  <details className="text-xs">
                    <summary className="cursor-pointer text-muted-foreground select-none">
                      {t("deliverPrUncommittedFiles")}
                    </summary>
                    <ul className="mt-1.5 flex max-h-32 flex-col gap-0.5 overflow-y-auto">
                      {leftovers.map((f) => (
                        <li key={f.file} className="flex min-w-0 gap-2">
                          <span className="w-3 shrink-0 font-mono text-muted-foreground">
                            {f.status}
                          </span>
                          <span
                            className="min-w-0 truncate font-mono"
                            title={f.file}
                          >
                            {f.file}
                          </span>
                        </li>
                      ))}
                    </ul>
                  </details>
                  <Label className="flex flex-col items-start gap-1.5 text-sm font-normal">
                    {t("deliverPrCommitMessageLabel")}
                    <Input
                      value={commitMessage}
                      onChange={(e) => setCommitMessage(e.target.value)}
                      disabled={submitting}
                    />
                  </Label>
                  <p className="text-xs text-muted-foreground">
                    {t("deliverPrUncommittedHint")}
                  </p>
                </div>
              ) : null}
              <ThreadCommentSection comment={comment} disabled={submitting} />
            </div>

            <DialogFooter>
              <Button
                type="button"
                variant="ghost"
                onClick={() => onOpenChange(false)}
                disabled={submitting}
              >
                {t("cancel")}
              </Button>
              <Button
                type="button"
                onClick={submit}
                disabled={submitting || remoteBlocked || messageMissing}
              >
                {submitting
                  ? t("deliverPrSubmitting")
                  : commits
                    ? opensOne
                      ? t("deliverPrCommitSubmit")
                      : t("deliverPrCommitPushSubmit")
                    : pushBack
                      ? t("deliverPrBackSubmit")
                      : intoOpen
                        ? t("deliverPrUpdateSubmit")
                        : t("deliverPrSubmit")}
              </Button>
            </DialogFooter>
          </>
        ) : (
          <>
            {remoteProblem ? (
              <DeliverRemoteBlocked
                problem={remoteProblem}
                onOpenSettings={() => {
                  void openSettingsWindow("version-control").catch((e) =>
                    toast.error(toErrorMessage(e))
                  )
                }}
              />
            ) : (
              <div className="flex justify-center py-6" role="status">
                <Loader2
                  className="size-5 animate-spin text-muted-foreground"
                  aria-label={t("deliverPrRemoteLoading")}
                />
              </div>
            )}
            <DialogFooter>
              <Button
                type="button"
                variant="ghost"
                onClick={() => onOpenChange(false)}
              >
                {t("deliverPrClose")}
              </Button>
              {remoteProblem ? (
                <Button
                  type="button"
                  onClick={() => setRemoteAttempt((n) => n + 1)}
                  disabled={rechecking}
                >
                  {rechecking ? (
                    <Loader2 className="animate-spin" />
                  ) : (
                    <RefreshCw />
                  )}
                  {rechecking
                    ? t("deliverPrRemoteChecking")
                    : t("deliverPrRemoteRecheck")}
                </Button>
              ) : null}
            </DialogFooter>
          </>
        )}
        {/* Inside the content, so it stacks over this dialog as a nested
            layer instead of reading as a click outside it. */}
        {task ? (
          <PrTextSettingsDialog
            open={prText.settingsOpen}
            onOpenChange={prText.setSettingsOpen}
            folderId={task.folder_id}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  )
}
