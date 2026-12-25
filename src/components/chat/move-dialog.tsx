"use client"

/**
 * "Move to account…": the entry of the conversation menus, and the dialog
 * that moves a conversation to another account of the same agent. Each
 * account says what goes along — the whole history, or a new session with a
 * summary — or why it can't take the conversation. The dialog also has "Stay
 * on this account": whether a usage limit may move the conversation.
 */

import { useEffect, useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { CircleAlert, Loader2, UserRoundCog } from "lucide-react"
import { toast } from "sonner"

import {
  AgentInstanceLabel,
  instanceChoices,
  useAgentInstances,
  type InstanceChoice,
} from "@/components/agents/instance-picker"
import { accountHoldOf } from "@/components/chat/composer/composer-account"
import {
  backgroundWorkOf,
  canTake,
  defaultTarget,
  ineligibleReason,
  movedByHand,
  needsSummary,
  newStartAccounts,
  openAccounts,
  useAccountName,
  useMovePlans,
  useMoveWords,
  type MovePlanRead,
  type MoveWords,
} from "@/components/chat/move-accounts"
import {
  ContinueInNewButton,
  type ContinuedConversation,
} from "@/components/chat/stranded-conversation"
import { Button } from "@/components/ui/button"
import { ContextMenuItem } from "@/components/ui/context-menu"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { DropdownMenuItem } from "@/components/ui/dropdown-menu"
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group"
import { Switch } from "@/components/ui/switch"
import {
  conversationStaysOnAccount,
  setConversationStayOnAccount,
  switchConversationInstance,
} from "@/lib/api/conversation-move"
import { toErrorMessage } from "@/lib/app-error"
import { formatConversationTitle } from "@/lib/conversation-title"
import type { DbConversationSummary } from "@/lib/types"
import { cn } from "@/lib/utils"
import type {
  ConversationRuntimeSession,
  ConversationRuntimeState,
} from "@/stores/conversation-runtime/shape"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

/** What a move, or a new conversation in its place, needs to know about the
 *  conversation. */
export type AccountMovable = ContinuedConversation &
  Pick<DbConversationSummary, "kind" | "agent_instance">

/**
 * "Move to account…" in a conversation's menu: there while the agent has two
 * accounts or more, and never for a conversation nobody moves by hand
 * (`movedByHand`). Render it inside the open menu only, so an idle row reads
 * no accounts.
 */
export function MoveToAccountMenuItem({
  variant,
  conversation,
  onSelect,
}: {
  variant: "context" | "dropdown"
  conversation: AccountMovable
  /** Open the dialog, outside the menu (which unmounts as it closes). */
  onSelect: () => void
}) {
  const t = useTranslations("ConversationMove")
  const { instances } = useAgentInstances()
  if (!movedByHand(conversation.kind)) return null
  const { shown } = instanceChoices(
    conversation.agent_type,
    instances,
    conversation.agent_instance
  )
  if (!shown) return null
  const Item = variant === "context" ? ContextMenuItem : DropdownMenuItem
  return (
    <Item onSelect={onSelect}>
      <UserRoundCog className="h-4 w-4" />
      {t("menuLabel")}
    </Item>
  )
}

/** The runtime session showing the saved conversation `id`: under its own id,
 *  or under the one its tab opened with as a draft. */
function sessionShowing(
  state: ConversationRuntimeState,
  id: number
): ConversationRuntimeSession | null {
  const own = state.byConversationId.get(id)
  if (own) return own
  for (const session of state.byConversationId.values()) {
    if (session.dbConversationId === id) return session
  }
  return null
}

/**
 * Mount it only while it is open: it checks every account as it mounts. It
 * stays with the conversation it was opened for, whatever its host shows
 * meanwhile.
 */
export function MoveDialog({
  conversation: opened,
  onClose,
}: {
  conversation: AccountMovable
  onClose: () => void
}) {
  const t = useTranslations("ConversationMove")
  const tNotices = useTranslations("Folder.chat.composerNotices")
  const [conversation] = useState(opened)
  const words = useMoveWords()
  const nameOf = useAccountName()
  const { instances } = useAgentInstances()
  // The live session knows best; a conversation that isn't open has only
  // its row, which names no account for the agent's default one.
  const live = useConversationRuntimeStore(
    (state) =>
      sessionShowing(state, conversation.id)?.transcript?.session.instance ??
      null
  )
  // The requests a move takes back: those that outlived their turn. One of a
  // turn still running stops the move instead.
  const outliving = useConversationRuntimeStore(
    (state) =>
      sessionShowing(state, conversation.id)?.transcript?.openRequests.filter(
        (request) => request.outlives_turn
      ).length ?? 0
  )
  const recorded =
    live ?? conversation.agent_instance ?? conversation.agent_type
  const accounts = useMemo(
    () => openAccounts(conversation.agent_type, instances, recorded),
    [conversation.agent_type, instances, recorded]
  )
  const ids = useMemo(() => accounts.map((choice) => choice.id), [accounts])
  const { plans, reload } = useMovePlans(conversation.id, ids)
  // The person's own choice, kept as it was made: it is never swapped for
  // another account, not even when it can't take the conversation any more.
  const [picked, setPicked] = useState<InstanceChoice | null>(null)
  const [moving, setMoving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  // The backend's word on where the conversation is; the recorded account
  // while it says nothing about it.
  const current = ids.find((id) => isSameAccount(plans.get(id))) ?? recorded
  const others = accounts.filter((choice) => choice.id !== current)
  // Its account was removed and none can take it: nothing to move to, only a
  // new conversation to go on in.
  const removed =
    accountHoldOf(conversation.agent_type, current, instances) === "removed"
  const newStarts = removed ? newStartAccounts(others, plans) : []
  const stranded = newStarts.length > 0
  // Where one can, those that need a summary are left out: the session that
  // would write it can't be opened without its account.
  const targets = removed
    ? others.filter((choice) => !needsSummary(plans.get(choice.id)))
    : others
  // What holds for every account is said once, above them.
  const blocker = targets
    .map((choice) => plans.get(choice.id))
    .find((read) => holdsEverywhere(read))
  const tasks =
    targets
      .map((choice) => backgroundWorkOf(plans.get(choice.id)))
      .find((found) => found !== null) ?? null
  const selected = picked ?? defaultTarget(targets, plans)
  const pickedGone =
    picked !== null && !targets.some((choice) => choice.id === picked.id)
  const target =
    selected && !pickedGone && canTake(plans.get(selected.id)) ? selected : null
  // A choice that is gone keeps its row, saying so.
  const rows = pickedGone ? [...targets, picked] : targets
  const pickAgain =
    picked !== null &&
    !blocker &&
    (pickedGone || (plans.has(picked.id) && target === null))

  const close = () => {
    if (!moving) onClose()
  }

  const move = async () => {
    if (!target || moving) return
    // Confirmed: from here on it is the person's choice.
    setPicked(target)
    setMoving(true)
    setError(null)
    try {
      const outcome = await switchConversationInstance({
        conversation_id: conversation.id,
        instance_id: target.id,
        action: tasks
          ? { type: "move", stop_background_work: true }
          : { type: "move" },
      })
      const stopped = outcome.stopped_tasks ?? []
      const notes = [
        stopped.length > 0
          ? t("toast.stopped", { tasks: stopped.join(", ") })
          : null,
        outcome.withdrawn_requests > 0
          ? t("toast.withdrawn", { count: outcome.withdrawn_requests })
          : null,
      ].filter((note) => note !== null)
      toast.success(
        outcome.pending
          ? t("toast.pending", { account: target.name })
          : t("toast.moved", { account: target.name }),
        notes.length > 0 ? { description: notes.join(" · ") } : undefined
      )
      if (!outcome.pending) {
        // Read again in place, so an open transcript shows the account it is
        // on now and the line where that starts.
        const store = useConversationRuntimeStore.getState()
        const shown = sessionShowing(store, conversation.id)
        if (shown?.transcript) {
          void store.actions.loadTranscript(shown.conversationId)
        }
      }
      onClose()
    } catch (e) {
      setError(words.error(e))
      setMoving(false)
      // Whatever refused it may hold for the other accounts too.
      reload()
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close()
      }}
    >
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t("title")}</DialogTitle>
          <DialogDescription>
            {t("intro", {
              title:
                formatConversationTitle(conversation.title) || t("untitled"),
            })}
          </DialogDescription>
        </DialogHeader>

        <p className="text-xs text-muted-foreground">
          {t("current", { account: nameOf(current) })}
        </p>
        <StayOnAccount
          conversationId={conversation.id}
          account={nameOf(current)}
          disabled={moving}
        />

        {blocker && !stranded ? (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-xl border border-border/70 bg-muted/40 px-3 py-2.5 text-sm"
          >
            <CircleAlert
              className="mt-0.5 size-4 shrink-0 text-tone-warning"
              aria-hidden="true"
            />
            <span className="min-w-0 flex-1">{readText(blocker, words)}</span>
            <Button size="xs" variant="outline" onClick={reload}>
              {t("checkAgain")}
            </Button>
          </div>
        ) : null}

        {stranded ? (
          <p
            role="status"
            className="rounded-xl border border-dashed px-3 py-2.5 text-sm text-muted-foreground"
          >
            {tNotices("accountStranded")}
          </p>
        ) : instances !== null && rows.length === 0 ? (
          <p className="rounded-xl border border-dashed px-3 py-2.5 text-sm text-muted-foreground">
            {t("noAccounts")}
          </p>
        ) : (
          <RadioGroup
            className="gap-2"
            aria-label={t("accounts")}
            value={selected?.id ?? ""}
            onValueChange={(id) =>
              setPicked(targets.find((choice) => choice.id === id) ?? null)
            }
            disabled={moving}
          >
            {rows.map((choice) => {
              const read = plans.get(choice.id)
              const gone = pickedGone && choice.id === picked?.id
              const allowed = !gone && canTake(read)
              const note = gone
                ? choice.id === current
                  ? words.refusal({ type: "same_instance" })
                  : t("plan.gone")
                : blocker || backgroundWorkOf(read)
                  ? null
                  : read
                    ? (readText(read, words) ?? t(`plan.${planKey(read)}`))
                    : t("plan.checking")
              return (
                <label
                  key={choice.id}
                  className={cn(
                    "flex items-start gap-3 rounded-xl border border-border/70 px-3 py-2.5",
                    allowed ? "cursor-pointer" : "opacity-70"
                  )}
                >
                  <RadioGroupItem
                    value={choice.id}
                    disabled={!allowed}
                    aria-label={choice.name}
                    className="mt-0.5"
                  />
                  <span className="flex min-w-0 flex-col gap-0.5">
                    <AgentInstanceLabel
                      choice={choice}
                      className="text-sm font-medium"
                    />
                    {note ? (
                      <span className="text-xs text-muted-foreground">
                        {note}
                      </span>
                    ) : null}
                  </span>
                </label>
              )
            })}
          </RadioGroup>
        )}

        {pickAgain && !stranded ? (
          <p role="status" className="text-xs text-tone-warning">
            {t("pickAgain", { account: picked.name })}
          </p>
        ) : null}
        {tasks ? (
          <p className="text-xs text-muted-foreground">
            {t("background.stops", { tasks: tasks.join(", ") })}
          </p>
        ) : null}
        {outliving > 0 && !blocker ? (
          <p className="text-xs text-muted-foreground">
            {t("withdraws", { count: outliving })}
          </p>
        ) : null}
        {error ? (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        ) : null}

        <DialogFooter>
          <Button variant="outline" onClick={close} disabled={moving}>
            {t("cancel")}
          </Button>
          {stranded ? (
            <ContinueInNewButton
              conversation={conversation}
              accounts={newStarts}
              onOpened={onClose}
            />
          ) : (
            <Button onClick={() => void move()} disabled={!target || moving}>
              {moving ? <Loader2 className="size-3.5 animate-spin" /> : null}
              {tasks ? t("stopAndMove") : t("move")}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/** "Stay on this account", which the limit card sets too: it takes effect at
 *  once, whether or not the conversation is moved then. */
function StayOnAccount({
  conversationId,
  account,
  disabled,
}: {
  conversationId: number
  account: string
  disabled: boolean
}) {
  const t = useTranslations("ConversationMove")
  const tLimit = useTranslations("UsageLimitRelay")
  // `null` until it is read.
  const [stays, setStays] = useState<boolean | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    let live = true
    conversationStaysOnAccount(conversationId).then(
      (value) => {
        if (live) setStays(value)
      },
      (e: unknown) => {
        if (live) setError(toErrorMessage(e))
      }
    )
    return () => {
      live = false
    }
  }, [conversationId])

  const change = async (next: boolean) => {
    setStays(next)
    setError(null)
    try {
      await setConversationStayOnAccount(conversationId, next)
    } catch (e) {
      setStays(!next)
      setError(toErrorMessage(e))
    }
  }

  return (
    <div className="space-y-1">
      <label className="flex items-start justify-between gap-3">
        <span className="flex min-w-0 flex-col gap-0.5">
          <span className="text-sm">{tLimit("stay")}</span>
          <span className="text-xs text-muted-foreground">
            {t("stay.hint", { account })}
          </span>
        </span>
        <Switch
          className="mt-0.5"
          aria-label={tLimit("stay")}
          checked={stays === true}
          disabled={disabled || stays === null}
          onCheckedChange={(next) => void change(next)}
        />
      </label>
      {error ? (
        <p role="alert" className="text-xs text-destructive">
          {t("stay.failed", { message: error })}
        </p>
      ) : null}
    </div>
  )
}

function isSameAccount(read: MovePlanRead | undefined): boolean {
  return (
    read?.state === "ready" &&
    read.plan.type === "refuse" &&
    read.plan.reason.type === "same_instance"
  )
}

/** A refusal that is the conversation's, not one account's: stopping its
 *  background work is not one, the move does that. */
function holdsEverywhere(read: MovePlanRead | undefined): boolean {
  if (read?.state !== "ready" || read.plan.type !== "refuse") return false
  if (read.plan.reason.type === "codeg_transcript") return true
  return ineligibleReason(read) !== null && backgroundWorkOf(read) === null
}

/** The words of a refusal or of a new session; `null` when the history goes
 *  along, or the check failed. */
function readText(read: MovePlanRead, words: MoveWords): string | null {
  if (read.state === "failed") return null
  if (read.plan.type === "refuse") return words.refusal(read.plan.reason)
  if (read.plan.type === "fresh_with_handoff") {
    return words.handoff(read.plan.why)
  }
  return null
}

/** How the history goes along, for a plan `readText` has no words for. */
function planKey(
  read: MovePlanRead
): "resume_in_group" | "transplant" | "unknown" {
  if (read.state === "failed") return "unknown"
  return read.plan.type === "resume_in_group" || read.plan.type === "transplant"
    ? read.plan.type
    : "unknown"
}
