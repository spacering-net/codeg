"use client"

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  useSwitchSource,
  type ComposerSource,
} from "@/components/chat/source-menu"
import { AttentionCard } from "@/components/chat/stop-card/attention-card"
import {
  useSourceFixes,
  type FixHandlers,
} from "@/components/chat/stop-card/source-fixes"
import type { StopFix } from "@/components/chat/stop-card/stop-card"
import { switchOptionOf } from "@/components/chat/stop-card/switch-option"
import type { AgentInstanceId } from "@/lib/agent-contract"
import { openSettingsWindow } from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import type { AgentType } from "@/lib/types"
import { useConversationStop } from "@/stores/conversation-stops-store"
import { setDraftSource } from "@/stores/draft-sources-store"
import { settleSourceRefusal } from "@/stores/source-refusals-store"
import { useSources } from "@/stores/sources-store"

import { ConversationGoneCard } from "./conversation-gone-card"
import { sourceNeedOf } from "./source-need"
import { SourceNeededCard } from "./source-needed-card"

export interface UseSourceNeededOptions {
  agentType: AgentType
  /** The surface's connection key, which a draft's pick is kept under. */
  contextKey: string
  /** `null` for a draft. */
  conversationId: number | null
  folderId: number | null
  /** What the surface's conversation, or draft, runs on. */
  composer: ComposerSource
  /** `false` while the agent itself has to be set up, which comes first. */
  enabled: boolean
  /** The agent guide on the same screen says what is missing already: the
   *  card comes up once a message waits for it. */
  guided?: boolean
  /** A message can go out now. */
  ready: boolean
  /** The agent couldn't be started. */
  failed: boolean
}

export interface SourceNeeded {
  /** Over the composer; `null` when there is nothing to settle. */
  card: ReactNode
  /** Rendered once by the surface: one stays open whatever becomes of the
   *  card. */
  dialogs: ReactNode
  /**
   * Takes a press of send while there is nothing to run on; absent otherwise.
   * The message stays in the composer, and `send` runs once by itself when
   * what was missing is there. It never does after that was given up or
   * failed, nor once the composer is about another draft, agent or folder.
   */
  onSendHeld: ((send: () => void) => void) | undefined
}

/** What a composer needs before anything can be sent, asked for and settled
 *  right there. */
export function useSourceNeeded({
  agentType,
  contextKey,
  conversationId,
  folderId,
  composer,
  enabled,
  guided = false,
  ready,
  failed,
}: UseSourceNeededOptions): SourceNeeded {
  const t = useTranslations("SourceNeeded")
  const { current } = useSources(agentType)
  const stopped = useConversationStop(conversationId) !== null
  const fixes = useSourceFixes(agentType)
  const switcher = useSwitchSource(conversationId)
  const [error, setError] = useState<string | null>(null)
  const [waits, setWaits] = useState(false)
  const heldSend = useRef<(() => void) | null>(null)
  // The way out chosen last, while it is on its way: a message waits for that
  // one, whatever else can be used meanwhile, and nothing that comes of an
  // earlier one is about it.
  const way = useRef<symbol | null>(null)
  const [underway, setUnderway] = useState(false)
  const cardRef = useRef<HTMLDivElement>(null)

  // What the next message goes to: the one picked for it, else the one in use.
  const inUse = composer.source
  const { onPick } = composer.menu
  const on = composer.menu.next?.instance ?? inUse
  const need = sourceNeedOf({ current, ...composer, source: on })
  // The card of a stopped conversation has the same ways out, but for another
  // agent picked for the next message.
  const shown = enabled && (!stopped || onPick) ? need : null

  const drop = useCallback(() => {
    heldSend.current = null
    setWaits(false)
  }, [])
  const leave = useCallback(() => {
    way.current = null
    setUnderway(false)
    drop()
  }, [drop])
  // Another draft, agent or folder is another matter.
  useEffect(
    () => leave,
    [leave, agentType, contextKey, conversationId, folderId]
  )
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect
    if (failed) drop()
  }, [failed, drop])
  const settled = waits && !underway && need === null
  const goes = settled && ready
  useEffect(() => {
    if (!goes) return
    const send = heldSend.current
    // eslint-disable-next-line react-hooks/set-state-in-effect
    drop()
    send?.()
  }, [goes, drop])

  /** Runs the next message on it; answers whether it will. */
  const goTo = async (id: AgentInstanceId): Promise<boolean> => {
    if (conversationId === null) {
      setDraftSource(contextKey, id)
      return true
    }
    // Another agent's, picked for the next message.
    if (onPick) {
      onPick(id)
      return true
    }
    if (!composer.refused) {
      // It can be used again: there is nothing to switch.
      if (id === on) return true
      if (id === inUse) return switcher.stay(id)
    }
    return switcher.pick(await switchOptionOf(conversationId, id))
  }
  /** Goes the way the user chose, and then uses what came of it. */
  const take = (
    run: (tell: FixHandlers) => void,
    then: (id: AgentInstanceId) => Promise<boolean> = goTo
  ) => {
    const mine = Symbol("way")
    way.current = mine
    setUnderway(true)
    setError(null)
    const over = (went: boolean, why?: string) => {
      if (way.current !== mine) return
      way.current = null
      setUnderway(false)
      if (went) return
      drop()
      if (why) setError(why)
    }
    run({
      onFixed: (id) => {
        if (way.current === mine) void then(id).then((went) => over(went))
      },
      onGivenUp: (why) => over(false, why),
    })
  }
  /** The rules pick it from now on: nothing to choose for this one. */
  const byTheRules = async () => {
    if (conversationId !== null) settleSourceRefusal(conversationId)
    return true
  }

  const folder = folderId === null ? undefined : () => fixes.folder(folderId)
  const fix = (what: StopFix) => {
    if (!on) return
    switch (what) {
      case "sign_in":
        return take((tell) => fixes.signIn(on, tell))
      case "change_key":
        return take((tell) => fixes.changeKey(on, tell))
      case "turn_on":
        return take((tell) => fixes.turnOn(on, tell))
      case "folder":
        return folder?.()
      case "add":
        return take((tell) => fixes.add(tell))
    }
  }

  const hold = (send: () => void) => {
    heldSend.current = send
    setWaits(true)
    setError(null)
    if (shown?.type === "none") take((tell) => fixes.add(tell))
    else cardRef.current?.querySelector("button")?.focus()
  }

  const note = waits ? t("thenSent") : null
  const onDismiss = waits ? drop : undefined
  const busy = fixes.busy || switcher.switching !== null
  let card: ReactNode = null
  if (shown && current && (waits || !guided)) {
    card =
      shown.type === "gone" && conversationId !== null && !onPick ? (
        <ConversationGoneCard
          conversationId={conversationId}
          current={current}
          instance={shown.instance}
          because={shown.because}
          picked={on !== inUse}
          stayOn={on === inUse || composer.menu.gone ? null : inUse}
          note={note}
          busy={busy}
          error={error}
          onSwitch={(option, keepAll) =>
            take(
              (tell) => tell.onFixed(option.instance),
              (id) =>
                id === inUse
                  ? switcher.stay(id)
                  : switcher.pick(option, keepAll)
            )
          }
          onFix={fix}
          onDismiss={onDismiss}
        />
      ) : (
        <SourceNeededCard
          need={shown}
          current={current}
          instead={
            composer.preview?.type === "picked"
              ? composer.preview.instance
              : null
          }
          note={note}
          busy={busy}
          error={error}
          onDismiss={onDismiss}
          actions={{
            use: (id) => take((tell) => tell.onFixed(id)),
            useAlways: (id) =>
              take((tell) => fixes.useAlways(id, tell), byTheRules),
            turnOn: (id) => take((tell) => fixes.turnOn(id, tell)),
            signIn: (id) => take((tell) => fixes.signIn(id, tell)),
            changeKey: (id) => take((tell) => fixes.changeKey(id, tell)),
            useFound: (which) => take((tell) => fixes.addFound(which, tell)),
            add: (start) => take((tell) => fixes.add(tell, start)),
            folder,
            manage: () => {
              openSettingsWindow("agents", { agentType }).catch(
                (failure: unknown) => toast.error(toErrorMessage(failure))
              )
            },
          }}
        />
      )
  } else if (settled) {
    card = (
      <AttentionCard
        slot="source-needed"
        inline
        busy
        title={t("sending")}
        dismiss={{ label: t("dontSend"), onClick: drop }}
      />
    )
  }

  return {
    card: card === null ? null : <div ref={cardRef}>{card}</div>,
    dialogs: (
      <>
        {fixes.dialogs}
        {switcher.dialogs}
      </>
    ),
    onSendHeld: shown ? hold : undefined,
  }
}
