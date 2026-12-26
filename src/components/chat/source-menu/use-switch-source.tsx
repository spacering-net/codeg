"use client"

import { useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useSourceName } from "@/components/agents/source-picker"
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
import type {
  AgentInstanceId,
  SwitchOption,
  SwitchWhen,
} from "@/lib/agent-contract"
import type { SwitchSourceInput } from "@/lib/api/conversation-source"
import { toErrorMessage } from "@/lib/app-error"
import { parseSourceError } from "@/lib/source-error"
import { switchConversationSource } from "@/stores/conversation-source-store"
import { useConversationRuntimeStore } from "@/stores/conversation-runtime/store"

import { SourceModelDialog } from "./source-model-dialog"
import { needsModel } from "./source-words"

type Going = Pick<SwitchSourceInput, "to" | "model" | "stopBackgroundWork">

type Question =
  | { type: "model"; to: AgentInstanceId }
  /** Background work still runs, which going there now would stop. */
  | { type: "busy"; going: Going; tasks: string[] }

/** Reads an open transcript again in place, so it shows the line where the
 *  conversation went on with another source. */
function reloadTranscript(conversationId: number): void {
  const { byConversationId, actions } = useConversationRuntimeStore.getState()
  // Under its own id, or the one its tab opened with as a draft.
  const shown =
    byConversationId.get(conversationId) ??
    [...byConversationId.values()].find(
      (session) => session.dbConversationId === conversationId
    )
  if (shown?.transcript) void actions.loadTranscript(shown.conversationId)
}

type Target = Pick<SwitchOption, "instance" | "same_model" | "model">

export interface SwitchSource {
  /** Goes on with `option`, once what has to be asked first is answered.
   *  Answers whether it did: not when that was cancelled, or failed. */
  pick: (option: Target) => Promise<boolean>
  /** Stays on the one in use after all. */
  stay: (current: AgentInstanceId) => Promise<boolean>
  /** The one it is going to now. */
  switching: AgentInstanceId | null
  /** The questions. Render them outside anything that closes. */
  dialogs: ReactNode
}

/**
 * Puts a conversation on another source: at once while nothing runs in it,
 * else with its next message. Asks for a model where the other one hasn't the
 * conversation's, and before it stops work running in the background.
 */
export function useSwitchSource(conversationId: number | null): SwitchSource {
  const t = useTranslations("SourceMenu")
  const nameOf = useSourceName()
  const [question, setQuestion] = useState<Question | null>(null)
  const [switching, setSwitching] = useState<AgentInstanceId | null>(null)
  // Whom to tell how the last one asked for ended.
  const asker = useRef<((went: boolean) => void) | null>(null)
  const finish = (went: boolean) => {
    const told = asker.current
    asker.current = null
    told?.(went)
  }

  const go = async (going: Going, when: SwitchWhen = "now") => {
    if (conversationId === null) {
      finish(false)
      return
    }
    setSwitching(going.to)
    try {
      const { next } = await switchConversationSource({
        conversationId,
        ...going,
        when,
      })
      if (when === "now" && !next) reloadTranscript(conversationId)
      finish(true)
    } catch (error) {
      const told = parseSourceError(error)
      if (told?.code === "source_busy") {
        setQuestion({ type: "busy", going, tasks: told.tasks })
      } else {
        toast.error(t("failed", { name: nameOf(going.to) }), {
          description:
            told?.code === "source_not_switched" && told.message
              ? told.message
              : toErrorMessage(error),
        })
        finish(false)
      }
    } finally {
      setSwitching(null)
    }
  }

  const answer = (going: Going) => {
    setQuestion(null)
    void go(going)
  }
  const giveUp = () => {
    setQuestion(null)
    finish(false)
  }
  const ask = (start: () => void) =>
    new Promise<boolean>((resolve) => {
      finish(false)
      asker.current = resolve
      start()
    })

  return {
    pick: (option) =>
      ask(() => {
        const to = option.instance
        if (needsModel(option)) setQuestion({ type: "model", to })
        else void go({ to })
      }),
    stay: (current) => ask(() => void go({ to: current }, "next_message")),
    switching,
    dialogs: (
      <>
        {question?.type === "model" ? (
          <SourceModelDialog
            source={question.to}
            onPicked={(model) => answer({ to: question.to, model })}
            onClose={giveUp}
          />
        ) : null}
        <AlertDialog
          open={question?.type === "busy"}
          onOpenChange={(open) => {
            if (!open) giveUp()
          }}
        >
          {question?.type === "busy" ? (
            <AlertDialogContent>
              <AlertDialogHeader>
                <AlertDialogTitle>{t("busy.title")}</AlertDialogTitle>
                <AlertDialogDescription>
                  {t("busy.description", {
                    name: nameOf(question.going.to),
                    tasks: question.tasks.join(", "),
                  })}
                </AlertDialogDescription>
              </AlertDialogHeader>
              <AlertDialogFooter>
                <AlertDialogCancel>{t("busy.cancel")}</AlertDialogCancel>
                <AlertDialogAction
                  onClick={(event) => {
                    // It closes with the question, not as a cancel.
                    event.preventDefault()
                    answer({ ...question.going, stopBackgroundWork: true })
                  }}
                >
                  {t("busy.stop")}
                </AlertDialogAction>
              </AlertDialogFooter>
            </AlertDialogContent>
          ) : null}
        </AlertDialog>
      </>
    ),
  }
}
