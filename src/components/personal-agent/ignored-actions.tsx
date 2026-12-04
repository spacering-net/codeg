"use client"

/** A card waiting on the owner, in the conversation: its own [Ignore] —
 *  its row in the activity let go of, the same as from there — and, once
 *  ignored as it stands (from either), its buttons folded away under a
 *  line that says so and unfolds them: the card reads as its row does, in
 *  "Needs you" and in "Suggestions" alike. A card answered in place (a
 *  question, a choice) folds what it is answered with. */

import { useMemo, useState } from "react"
import { useTranslations } from "next-intl"
import { ChevronRight, EyeOff } from "lucide-react"

import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { useBotId } from "@/contexts/personal-agent-context"
import { cn } from "@/lib/utils"
import {
  botKey,
  useCardIgnore,
  usePersonalAgentActivity,
} from "@/stores/personal-agent-activity-store"

import { CardIgnoreButton } from "./aux-parts/activity/row-dismiss"
import { SHEET_PART, SheetActions } from "./shared"

export { CardIgnoreButton }

/** Whether the card on timeline row `rowId` is ignored as it stands, as
 *  the page's last read of its activity says. */
export function useCardIgnored(rowId: number): boolean {
  const botId = useBotId()
  return useCardIgnore(botId, rowId) === "ignored"
}

/** What the assistant's own prompts the owner ignored as they stand were
 *  asked under (a permission's request, a question's, a plan approval's):
 *  how a prompt drawn from its session, not its row, knows it. */
export function useIgnoredPrompts(): ReadonlySet<string> {
  const botId = useBotId()
  const ids = usePersonalAgentActivity(
    (s) => s.reads[botKey(botId)]?.view?.ignored_prompts
  )
  return useMemo(() => new Set(ids ?? []), [ids])
}

/** Buttons folded under "Ignored", a click away. Its own state, so every
 *  time the card is ignored anew — answered, back open, ignored again —
 *  they start folded. `band`: a card's last band (`SheetActions`); else a
 *  line inside a part (an entry of a grouped card). `contentClassName`:
 *  what it folds is laid out so — a row of buttons unless said. `open` /
 *  `onOpenChange`: held by the card, when unfolding it shows more of it
 *  than what it folds (a plan's steps' own buttons). */
export function IgnoredFold({
  children,
  band = true,
  className,
  contentClassName = "flex flex-wrap items-center gap-2",
  open: heldOpen,
  onOpenChange,
}: {
  children: React.ReactNode
  band?: boolean
  className?: string
  contentClassName?: string
  open?: boolean
  onOpenChange?: (open: boolean) => void
}) {
  const t = useTranslations("PersonalAgent.feed")
  const [ownOpen, setOwnOpen] = useState(false)
  const open = heldOpen ?? ownOpen
  const setOpen = onOpenChange ?? setOwnOpen
  return (
    <Collapsible
      open={open}
      onOpenChange={setOpen}
      className={cn(band && SHEET_PART, "flex flex-col gap-2.5", className)}
      data-pa-card-folded
    >
      <CollapsibleTrigger
        className="group/fold flex w-fit items-center gap-1.5 text-xs text-muted-foreground outline-none hover:text-foreground focus-visible:underline"
        title={open ? t("hideActions") : t("showActions")}
        data-pa-card-fold
      >
        <EyeOff aria-hidden className="size-3.5" />
        {t("ignored")}
        <ChevronRight
          aria-hidden
          className="size-3.5 transition-transform group-data-[state=open]/fold:rotate-90 rtl:-scale-x-100"
        />
      </CollapsibleTrigger>
      <CollapsibleContent data-pa-sheet-actions className={contentClassName}>
        {children}
      </CollapsibleContent>
    </Collapsible>
  )
}

/** A card's buttons (`SheetActions`) — while it waits on the owner
 *  (`waiting`), its [Ignore] last; folded under "Ignored" once they ignored
 *  it as it stands. */
export function CardActions({
  rowId,
  waiting,
  className,
  children,
}: {
  rowId: number
  waiting: boolean
  className?: string
  children: React.ReactNode
}) {
  const ignored = useCardIgnored(rowId)
  // Ignored, and waiting on the owner again for something else (a pull
  // request that can no longer be read): its [Ignore] with the rest.
  if (waiting && ignored)
    return (
      <IgnoredFold>
        {children}
        <CardIgnoreButton rowId={rowId} />
      </IgnoredFold>
    )
  return (
    <SheetActions className={className}>
      {children}
      {waiting ? <CardIgnoreButton rowId={rowId} /> : null}
    </SheetActions>
  )
}
