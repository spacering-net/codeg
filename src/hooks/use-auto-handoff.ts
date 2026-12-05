"use client"

import { useEffect, useRef, useState } from "react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import {
  acpAutoHandoff,
  type AutoHandoffAgentPrefs,
  type AutoHandoffSettings,
  getAutoHandoffSettings,
} from "@/lib/api"
import { agentAccountKey } from "@/lib/agent-accounts"
import {
  applyHandoffResultInTab,
  type HandoffTabAcpActions,
  type HandoffTabRuntimeActions,
} from "@/lib/apply-handoff-result"
import {
  extractCurrentSelectorPrefs,
  findAutoHandoffFailure,
  formatResetTime,
} from "@/lib/auto-handoff"
import { subscribe } from "@/lib/platform"
import { getSavedPrefsForConnect } from "@/lib/selector-prefs-storage"
import { getActiveRemoteConnectionId } from "@/lib/transport"
import {
  AUTO_HANDOFF_SETTINGS_CHANGED_EVENT,
  type AgentType,
  type SessionConfigOptionInfo,
  type SessionFailureRecord,
  type SessionModeStateInfo,
} from "@/lib/types"
import { beginConversationHandoff } from "@/stores/conversation-handoff-store"

const DEFAULT_SETTINGS: AutoHandoffSettings = {
  enabled: false,
  fallbackAgents: [],
  minRemainingPercent: 5,
  maxConsecutiveHandoffs: 4,
}

export interface UseAutoHandoffParams {
  conversationId: number | null
  sourceAgentType: AgentType
  sourceAccountId: string | null
  sourceExternalId: string | null
  accountPreferenceKey: string | null
  title?: string | null
  canRecoverSession: boolean
  isTopLevelConversation: boolean
  handoffBusy: boolean
  handoffDialogOpen: boolean
  hasSentMessage: boolean
  connectionStatus: string | null
  hasPendingUserMessage: boolean
  sessionFailures: SessionFailureRecord[]
  connectionError: string | null
  connectionErrorLevel?: string | null
  modes: SessionModeStateInfo | null
  configOptions: SessionConfigOptionInfo[] | null
  acp: HandoffTabAcpActions
  runtime: HandoffTabRuntimeActions
}

/**
 * Watches an active top-level conversation for terminal usage-limit or
 * account-access failures when automatic hand-off is enabled, and transitions
 * the same tab in place to the best alternate account or fallback agent.
 */
export function useAutoHandoff({
  conversationId,
  sourceAgentType,
  sourceAccountId,
  sourceExternalId,
  accountPreferenceKey,
  title,
  canRecoverSession,
  isTopLevelConversation,
  handoffBusy,
  handoffDialogOpen,
  hasSentMessage,
  connectionStatus,
  hasPendingUserMessage,
  sessionFailures,
  connectionError,
  connectionErrorLevel,
  modes,
  configOptions,
  acp,
  runtime,
}: UseAutoHandoffParams): void {
  const t = useTranslations("Folder.chat.autoHandoff")
  const [settings, setSettings] =
    useState<AutoHandoffSettings>(DEFAULT_SETTINGS)
  const inFlightRef = useRef(false)
  const armedRef = useRef(false)
  const handledKeysRef = useRef<Set<string>>(new Set())
  const previousEnabledRef = useRef(false)
  const previousConversationRef = useRef<number | null>(conversationId)

  useEffect(() => {
    let cancelled = false
    void getAutoHandoffSettings()
      .then((loaded) => {
        if (!cancelled) setSettings(loaded)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    let disposed = false
    let unsubscribe: (() => void) | undefined
    void subscribe<AutoHandoffSettings>(
      AUTO_HANDOFF_SETTINGS_CHANGED_EVENT,
      (remote) => {
        setSettings(remote)
      }
    )
      .then((fn) => {
        if (disposed) fn()
        else unsubscribe = fn
      })
      .catch(() => {})
    return () => {
      disposed = true
      unsubscribe?.()
    }
  }, [])

  // Reset per-conversation arm/dedupe state when switching tabs/chats.
  useEffect(() => {
    if (previousConversationRef.current !== conversationId) {
      previousConversationRef.current = conversationId
      armedRef.current = false
      handledKeysRef.current = new Set()
    }
  }, [conversationId])

  // Only arm after a live turn runs in this session so opening an old chat
  // with a replayed historical failure never triggers an unexpected switch.
  useEffect(() => {
    if (
      connectionStatus === "prompting" ||
      hasPendingUserMessage ||
      hasSentMessage
    ) {
      armedRef.current = true
    }
  }, [connectionStatus, hasPendingUserMessage, hasSentMessage])

  // When the user flips auto-handoff on, ignore any banner already on screen.
  useEffect(() => {
    if (settings.enabled && !previousEnabledRef.current) {
      const existing = findAutoHandoffFailure(
        sessionFailures,
        connectionError,
        connectionErrorLevel,
        sourceExternalId
      )
      if (existing) handledKeysRef.current.add(existing.key)
    }
    previousEnabledRef.current = settings.enabled
  }, [
    settings.enabled,
    sessionFailures,
    connectionError,
    connectionErrorLevel,
    sourceExternalId,
  ])

  useEffect(() => {
    if (!settings.enabled) return
    if (!canRecoverSession || !isTopLevelConversation) return
    if (conversationId == null || !sourceExternalId) return
    if (handoffBusy || handoffDialogOpen || inFlightRef.current) return
    if (connectionStatus === "prompting" || connectionStatus === "connecting") {
      return
    }
    if (!armedRef.current) return

    const signal = findAutoHandoffFailure(
      sessionFailures,
      connectionError,
      connectionErrorLevel,
      sourceExternalId
    )
    if (!signal || handledKeysRef.current.has(signal.key)) return

    handledKeysRef.current.add(signal.key)
    inFlightRef.current = true
    const endHandoff = beginConversationHandoff(conversationId)
    const backend = getActiveRemoteConnectionId()

    const livePrefs = extractCurrentSelectorPrefs(modes, configOptions)
    const savedPrefs = getSavedPrefsForConnect(
      accountPreferenceKey ?? agentAccountKey(sourceAgentType, sourceAccountId)
    )
    const preferredModeId = livePrefs.modeId ?? savedPrefs.modeId ?? null
    const preferredConfigValues =
      Object.keys(livePrefs.configValues).length > 0
        ? livePrefs.configValues
        : (savedPrefs.configValues ?? {})

    const fallbackPrefs: Partial<Record<AgentType, AutoHandoffAgentPrefs>> = {}
    for (const agent of settings.fallbackAgents) {
      const prefs = getSavedPrefsForConnect(agentAccountKey(agent, null))
      if (
        prefs.modeId ||
        (prefs.configValues && Object.keys(prefs.configValues).length > 0)
      ) {
        fallbackPrefs[agent] = {
          modeId: prefs.modeId ?? null,
          configValues: prefs.configValues ?? {},
        }
      }
    }

    void acpAutoHandoff({
      conversationId,
      sourceAgentType,
      sourceAccountId,
      sourceExternalId,
      failureCategory: signal.category,
      failureSeverity: signal.severity,
      failureMessage: signal.message,
      preferredModeId,
      preferredConfigValues,
      fallbackPrefs,
    })
      .then(async (outcome) => {
        if (getActiveRemoteConnectionId() !== backend) return
        if (outcome.status === "handed_off") {
          await applyHandoffResultInTab({
            conversationId,
            result: outcome.result,
            title,
            acp,
            runtime,
          })
          // Keep armed so a chained limit on the new target can also recover.
          armedRef.current = true
          toast.success(t("continued", { target: outcome.targetLabel }))
        } else if (outcome.status === "exhausted") {
          const resetLabel = formatResetTime(outcome.nextResetAt)
          toast.warning(
            resetLabel
              ? t("exhaustedWithReset", { reset: resetLabel })
              : t("exhausted")
          )
        }
      })
      .catch(() => {
        // Leave the original conversation and its failure banner intact.
      })
      .finally(() => {
        endHandoff()
        inFlightRef.current = false
      })
  }, [
    settings.enabled,
    settings.fallbackAgents,
    canRecoverSession,
    isTopLevelConversation,
    conversationId,
    sourceAgentType,
    sourceAccountId,
    sourceExternalId,
    accountPreferenceKey,
    title,
    handoffBusy,
    handoffDialogOpen,
    connectionStatus,
    sessionFailures,
    connectionError,
    connectionErrorLevel,
    modes,
    configOptions,
    acp,
    runtime,
    t,
  ])
}
