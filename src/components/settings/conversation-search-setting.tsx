"use client"

/**
 * Settings › General: whether a search reads what conversations say, or only
 * their titles. On unless the user turned it off.
 *
 * Off, the backend drops the text it kept. An agent's CLI may have deleted
 * the transcript since, so for some conversations that text is the only copy:
 * turning it off asks first, turning it on doesn't.
 *
 * The backend tells every window of a change and of how far it has read. An
 * older one has no such search, and the row is left out.
 */

import { useEffect, useRef, useState } from "react"
import { TextSearch } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  SettingsError,
  SettingsSection,
} from "@/components/shared/settings-section"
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
import { Switch } from "@/components/ui/switch"
import {
  CONVERSATION_SEARCH_STATUS_EVENT,
  getConversationSearchStatus,
  setConversationSearchEnabled,
  type ConversationSearchStatus,
} from "@/lib/api/conversation-search"
import { toErrorMessage } from "@/lib/app-error"
import { isUnsupportedCommandError } from "@/lib/harness/errors"
import { onTransportReconnect, subscribe } from "@/lib/platform"

export function ConversationSearchSetting() {
  const t = useTranslations("ConversationSearch.settings")
  // Null until the backend has said.
  const [status, setStatus] = useState<ConversationSearchStatus | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  // The value being written, shown at once; null when none is.
  const [pending, setPending] = useState<boolean | null>(null)
  const [asking, setAsking] = useState(false)
  // Counts reads, saves and events: a read that another of them overtook
  // answers with what was before it.
  const latest = useRef(0)

  useEffect(() => {
    let left = false
    let unsubscribe: (() => void) | undefined

    const read = async () => {
      const mine = ++latest.current
      try {
        const next = await getConversationSearchStatus()
        if (!left && mine === latest.current) setStatus(next)
      } catch (error) {
        if (left || isUnsupportedCommandError(error)) return
        console.error("[Settings] load conversation search failed:", error)
        setLoadError(toErrorMessage(error))
      }
    }

    subscribe<ConversationSearchStatus>(
      CONVERSATION_SEARCH_STATUS_EVENT,
      (next) => {
        if (left) return
        latest.current += 1
        setStatus(next)
      }
    )
      .then((off) => {
        if (left) off()
        else unsubscribe = off
      })
      .catch(() => {})
      // Read once it listens, so no change falls between the two.
      .finally(() => {
        if (!left) void read()
      })
    // What was told while the connection was down is lost.
    const offReconnect = onTransportReconnect(() => void read())

    return () => {
      left = true
      unsubscribe?.()
      offReconnect?.()
    }
  }, [])

  const save = async (next: boolean) => {
    setPending(next)
    try {
      const answer = await setConversationSearchEnabled(next)
      latest.current += 1
      // An event that has the new value already is no older than the answer.
      setStatus((now) => (now?.enabled === answer.enabled ? now : answer))
    } catch (error) {
      toast.error(t("saveFailed", { message: toErrorMessage(error) }))
    } finally {
      setPending(null)
    }
  }

  if (!status && !loadError) return null

  const checked = pending ?? status?.enabled ?? true

  return (
    <>
      <SettingsSection
        icon={TextSearch}
        title={t("title")}
        description={
          <>
            {t("description")}
            {checked && status?.building ? (
              <span className="mt-1 block tabular-nums">
                {t("progress", { done: status.done, total: status.total })}
              </span>
            ) : null}
          </>
        }
        htmlFor="conversation-search"
        control={
          <Switch
            id="conversation-search"
            checked={checked}
            // Inert until the stored value is known, like the page's others.
            disabled={!status || pending !== null}
            onCheckedChange={(next) => {
              if (next) void save(true)
              else setAsking(true)
            }}
          />
        }
      >
        {!status && loadError ? (
          <SettingsError>
            {t("loadFailed", { message: loadError })}
          </SettingsError>
        ) : null}
      </SettingsSection>

      <AlertDialog open={asking} onOpenChange={setAsking}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("confirm.title")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("confirm.description")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("confirm.cancel")}</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              onClick={() => void save(false)}
            >
              {t("confirm.turnOff")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
