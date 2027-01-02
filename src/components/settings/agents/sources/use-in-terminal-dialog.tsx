"use client"

import { useCallback, useState } from "react"
import { Loader2 } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { SettingsError } from "@/components/shared/settings-section"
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
import { Button } from "@/components/ui/button"
import { useRead } from "@/hooks/use-read"
import { changeTerminalSource } from "@/lib/api/sources"
import { toErrorMessage } from "@/lib/app-error"
import { sourceLabel } from "@/lib/source-label"

import type { OwnBefore, SourceItem } from "./source-view"

interface UseInTerminalDialogProps {
  /** The one for the terminal to use; kept while the dialog closes. */
  item: SourceItem | null
  agent: string
  /** What the list shows of the agent's own settings now. */
  own: OwnBefore | null
  open: boolean
  onOpenChange: (open: boolean) => void
}

/** The question before the terminal is given a source: what it uses now, what
 *  is written where, and what becomes of what was there. */
export function UseInTerminalDialog({
  item,
  open,
  onOpenChange,
  ...question
}: UseInTerminalDialogProps) {
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogContent>
        {item ? (
          <TerminalQuestion
            key={item.source.id}
            {...question}
            item={item}
            onClose={() => onOpenChange(false)}
          />
        ) : null}
      </AlertDialogContent>
    </AlertDialog>
  )
}

function TerminalQuestion({
  item,
  agent,
  own,
  onClose,
}: Pick<UseInTerminalDialogProps, "agent" | "own"> & {
  item: SourceItem
  onClose: () => void
}) {
  const t = useTranslations("SourceSettings")
  const tLabel = useTranslations("Sources.label")
  const { source, name } = item
  const { id } = source
  const {
    value: change,
    error: unread,
    retry,
  } = useRead(useCallback(() => changeTerminalSource(id, false), [id]))
  const [changing, setChanging] = useState(false)
  const [failed, setFailed] = useState<string | null>(null)
  const error = failed ?? unread
  // As it is called now, unless its id is all the backend has.
  const to = change && change.to !== id ? change.to : name

  const keep =
    own?.keep === "as_provider"
      ? t("terminal.keep.as_provider")
      : own?.keep === "add_again"
        ? t("terminal.keep.add_again", { add: t("addButton") })
        : null

  const confirm = () => {
    setChanging(true)
    setFailed(null)
    changeTerminalSource(id, true).then(
      () => {
        onClose()
        toast.success(t("terminal.done", { name: to }))
      },
      (failure: unknown) => {
        setChanging(false)
        setFailed(toErrorMessage(failure))
      }
    )
  }

  return (
    <>
      <AlertDialogHeader>
        <AlertDialogTitle>{t("terminal.title", { name: to })}</AlertDialogTitle>
        <AlertDialogDescription asChild>
          <div className="space-y-2">
            {change ? (
              <>
                <p>
                  {change.from
                    ? t("terminal.fromTo", {
                        from: sourceLabel(
                          { id, source_type: "login", ...change.from },
                          agent,
                          tLabel
                        ),
                        to,
                      })
                    : t("terminal.to", { to })}
                </p>
                {change.files.length > 0 ? (
                  <div className="space-y-2">
                    <p>
                      {/* A login is used once nothing goes before it. */}
                      {source.source_type === "login"
                        ? t("terminal.takenOut")
                        : t("terminal.written")}
                    </p>
                    <ul className="space-y-1 rounded-lg border border-border/70 bg-muted/40 px-3 py-2">
                      {change.files.map((file) => (
                        <li
                          key={file}
                          className="font-mono text-xs break-all text-foreground select-text"
                        >
                          {file}
                        </li>
                      ))}
                    </ul>
                    <p>{t("terminal.copies")}</p>
                  </div>
                ) : null}
                {own ? (
                  <p>
                    {t("terminal.ownLeaves", { name: own.name })} {keep}
                  </p>
                ) : null}
                <p>{t("terminal.once")}</p>
              </>
            ) : unread ? null : (
              <p role="status" className="flex items-center gap-2">
                <Loader2 aria-hidden className="size-3.5 animate-spin" />
                {t("terminal.checking")}
              </p>
            )}
          </div>
        </AlertDialogDescription>
      </AlertDialogHeader>
      {error ? <SettingsError>{error}</SettingsError> : null}
      <AlertDialogFooter>
        <AlertDialogCancel disabled={changing}>
          {t("terminal.cancel")}
        </AlertDialogCancel>
        {unread ? (
          <Button type="button" variant="outline" onClick={retry}>
            {t("terminal.retry")}
          </Button>
        ) : null}
        <AlertDialogAction
          // Not before it was said what that means.
          disabled={changing || !change}
          onClick={(event) => {
            // It closes once it is done.
            event.preventDefault()
            confirm()
          }}
        >
          {changing ? (
            <Loader2 aria-hidden className="size-3.5 animate-spin" />
          ) : null}
          {t("detail.useInTerminal")}
        </AlertDialogAction>
      </AlertDialogFooter>
    </>
  )
}
