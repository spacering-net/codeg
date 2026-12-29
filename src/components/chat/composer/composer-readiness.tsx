"use client"

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useFormatter, useTranslations } from "next-intl"
import { Check, Copy, Loader2 } from "lucide-react"
import { toast } from "sonner"

import { useAgentSetup } from "@/components/agents/agent-guide"
import {
  installProgressText,
  isReady,
  missingRuntime,
  readinessStatus,
  tooOldText,
  type ReadinessStatus,
  type RowAction,
} from "@/components/agents/readiness-row"
import { useSourceChoices } from "@/components/agents/source-picker"
import { NoticeLine } from "@/components/chat/composer/composer-notice"
import { Button } from "@/components/ui/button"
import { useAcpActions } from "@/contexts/acp-connections-context"
import { declinedTrustFolder } from "@/lib/acp-error-presentation"
import type {
  AgentInstanceId,
  ReadinessFix,
  ReadinessSnapshot,
} from "@/lib/agent-contract"
import { openWelcomePage, shouldOfferAgentGuide } from "@/lib/api/onboarding"
import { toErrorMessage } from "@/lib/app-error"
import { getAgentLabel } from "@/lib/custom-agents"
import { openUrl } from "@/lib/platform"
import { findSource, hasSignIn, keyIsOurs, shutOutBy } from "@/lib/source-label"
import type { AgentType } from "@/lib/types"
import { copyTextToClipboard } from "@/lib/utils"
import { useSources } from "@/stores/sources-store"

type ReadinessT = ReturnType<typeof useTranslations<"AgentReadiness">>
type Format = ReturnType<typeof useFormatter>

const COPIED_RESET_MS = 2000

/** The program itself isn't there, or not in a version Codeg can run. */
const AGENT_MISSING: readonly ReadinessStatus[] = [
  "not_installed",
  "installing",
  "install_failed",
  "too_old",
  "needs_runtime",
]

/** A source's state in the words its readiness row uses. */
function statusLabel(
  t: ReadinessT,
  format: Format,
  status: ReadinessStatus,
  snapshot: ReadinessSnapshot
): string {
  switch (status) {
    case "ready":
      return t("status.ready")
    case "checking":
      return t("status.checking")
    case "installing":
      return snapshot.install.type === "installing"
        ? installProgressText(t, format, snapshot.install)
        : t("status.installing")
    case "install_failed":
      return t("status.installFailed")
    case "needs_sign_in":
      return t("status.needsSignIn")
    case "too_old":
      return tooOldText(t, snapshot)
    case "needs_runtime":
      return t("status.needsRuntime", { runtime: missingRuntime(snapshot) })
    case "not_installed":
      return t("status.notInstalled")
    case "disabled":
      return t("status.disabled")
    case "broken":
      return t("status.broken")
    case "unknown":
      return t("status.unknown")
  }
}

function fixLabel(
  t: ReadinessT,
  fix: ReadinessFix | undefined,
  snapshot: ReadinessSnapshot
): string | null {
  switch (fix) {
    case "enable":
      return t("fix.enable")
    case "install":
      return t("fix.install")
    case "install_runtime":
      return t("fix.installRuntime", { runtime: missingRuntime(snapshot) })
    case "use_managed":
      return t("fix.useManaged")
    case "update_mine":
      return t("fix.updateMine")
    case "sign_in":
      return t("fix.signIn")
    case "repair_shared_folder":
      return t("fix.repairSharedFolder")
    case "choose_binary":
      return t("fix.chooseBinary")
    default:
      return null
  }
}

/** The readiness of the source a composer is set to, when it can't start:
 *  one line in its readiness row's words, with the action that fixes it. */
export function ComposerReadinessLine({
  snapshot,
  name,
  state,
  action,
  busy = false,
  error,
  onFix,
  onSetUp,
}: {
  snapshot: ReadinessSnapshot
  name: string
  /** The state in words, where its source says more than the snapshot. */
  state?: string
  /** In place of the button for the snapshot's fix; `null`: none. */
  action?: RowAction | null
  busy?: boolean
  error?: string | null
  onFix: (fix: ReadinessFix) => void
  /** Opens the guided setup at this source. */
  onSetUp: () => void
}) {
  const t = useTranslations("AgentReadiness")
  const tn = useTranslations("Folder.chat.composerNotices")
  const format = useFormatter()
  const [copied, setCopied] = useState(false)
  useEffect(() => {
    if (!copied) return
    const timer = setTimeout(() => setCopied(false), COPIED_RESET_MS)
    return () => clearTimeout(timer)
  }, [copied])
  const status = readinessStatus(snapshot)
  const moving = status === "installing" || status === "checking"
  const fix = moving ? undefined : snapshot.fix
  const label = fixLabel(t, fix, snapshot)
  const fixIt: RowAction | null =
    fix && label
      ? {
          label: status === "install_failed" ? t("retry") : label,
          onClick: () => onFix(fix),
        }
      : null
  const main = moving || action === undefined ? fixIt : action
  const command =
    status === "too_old" ? (snapshot.update_command ?? null) : null
  return (
    <NoticeLine
      slot="composer-readiness"
      moving={moving}
      text={tn("agentStatus", {
        agent: name,
        status: state ?? statusLabel(t, format, status, snapshot),
      })}
      error={error}
    >
      {command ? (
        <Button
          type="button"
          variant="ghost"
          size="xs"
          title={command}
          onClick={() => {
            void copyTextToClipboard(command).then((ok) => {
              if (ok) setCopied(true)
            })
          }}
        >
          {copied ? <Check /> : <Copy />}
          {copied ? t("copied") : t("copyCommand")}
        </Button>
      ) : null}
      {!moving ? (
        <Button type="button" variant="ghost" size="xs" onClick={onSetUp}>
          {tn("setUp")}
        </Button>
      ) : null}
      {main ? (
        <Button type="button" size="xs" disabled={busy} onClick={main.onClick}>
          {busy ? <Loader2 className="animate-spin" aria-hidden /> : null}
          {main.label}
        </Button>
      ) : null}
    </NoticeLine>
  )
}

/** The user said not to trust the folder, so the agent never started there. */
export function ComposerTrustLine({
  message,
  onAskAgain,
}: {
  message: string
  onAskAgain: () => void
}) {
  const t = useTranslations("Folder.chat.composerNotices")
  return (
    <NoticeLine slot="composer-trust" text={message}>
      <Button type="button" size="xs" onClick={onAskAgain}>
        {t("trustAskAgain")}
      </Button>
    </NoticeLine>
  )
}

export interface UseComposerReadinessOptions {
  /** The source the composer is set to; `null` for none (no agent on). */
  instance: AgentInstanceId | null
  agentType: AgentType
  /** Read while the surface is the one in use. */
  enabled: boolean
  /** The agent is answering here: whatever is said of it since, it can run. */
  answering: boolean
  /** The new-conversation screen, where the agent guide may already show
   *  every agent's row. */
  welcome: boolean
  /** The source became ready while this was up: connect to it. */
  onReady: () => void
}

export interface ComposerReadiness {
  /** The line over the composer, or `null`. */
  notice: ReactNode
  /** The fixes' dialogs. Rendered once by the surface, outside the composer:
   *  one stays open whatever becomes of the line. */
  dialogs: ReactNode
  /** The source can't start as it is. */
  blocked: boolean
  /** It can't because the agent itself has to be set up first. */
  agentMissing: boolean
  /** The agent guide on the same screen lists every agent already, with what
   *  each one needs. */
  guided: boolean
  /** Its models are listed only once signed in, which this opens. */
  signInForModels: (() => void) | undefined
}

/** Why the composer's source can't run, told and fixed in place. */
export function useComposerReadiness({
  instance,
  agentType,
  enabled,
  answering,
  welcome,
  onReady,
}: UseComposerReadinessOptions): ComposerReadiness {
  const tStatus = useTranslations("Sources.status")
  const tAction = useTranslations("AcpAgentSettings.list.action")
  const setup = useAgentSetup({ enabled: enabled && instance !== null })
  const { fix, installGuide, changeKey, busy, errors, snapshots, dialogs } =
    setup
  const found =
    snapshots?.find((candidate) => candidate.instance === instance) ?? null
  // Being looked at again: what was found before stands until then.
  const checking = found !== null && readinessStatus(found) === "checking"
  const [settled, setSettled] = useState<ReadinessSnapshot | null>(null)
  if (found !== null && !checking && found !== settled) setSettled(found)
  const snapshot = checking && settled?.instance === instance ? settled : found
  const choices = useSourceChoices(agentType, instance)
  const held = choices.shown
    ? choices.options.find((choice) => choice.id === choices.selected)
    : undefined
  const name =
    held && !held.removed
      ? `${getAgentLabel(agentType)} · ${held.name}`
      : getAgentLabel(agentType)

  // The guide lists every agent with the same actions; no line under it.
  // Unknown until asked, and the line waits for the answer.
  const [guideOffered, setGuideOffered] = useState<boolean | null>(null)
  const askGuide = enabled && welcome
  useEffect(() => {
    if (!askGuide) return
    let cancelled = false
    shouldOfferAgentGuide()
      .then((offered) => {
        if (!cancelled) setGuideOffered(offered)
      })
      .catch(() => {
        if (!cancelled) setGuideOffered(false)
      })
    return () => {
      cancelled = true
    }
  }, [askGuide])
  const guideShown =
    welcome && guideOffered !== false && !(snapshots ?? []).some(isReady)

  const ready = snapshot !== null && isReady(snapshot)
  const status = snapshot ? readinessStatus(snapshot) : null
  // A first `checking` passes on its own and settles into one of the others.
  const blocked =
    snapshot !== null && !ready && !answering && status !== "checking"
  const agentMissing =
    blocked && status !== null && AGENT_MISSING.includes(status)

  const onReadyRef = useRef(onReady)
  useEffect(() => {
    onReadyRef.current = onReady
  }, [onReady])
  // The source last seen unable to start, so only its own recovery counts:
  // not a switch to one that is ready already.
  const blockedRef = useRef<AgentInstanceId | null>(null)
  useEffect(() => {
    if (blocked) {
      blockedRef.current = instance
      return
    }
    if (!ready) return
    const recovered = blockedRef.current === instance
    blockedRef.current = null
    if (recovered) onReadyRef.current()
  }, [blocked, ready, instance])

  const signIn = useCallback(() => {
    if (instance) fix(instance, "sign_in")
  }, [fix, instance])
  const { kinds } = useSources()
  const source = instance ? findSource(kinds, instance) : null
  const byKey = source !== null && !hasSignIn(source)
  // Which of the two it is isn't known before its connections are.
  const unread = kinds === null
  const signedOut =
    snapshot !== null &&
    !unread &&
    !byKey &&
    (status === "needs_sign_in" || snapshot.auth === "signed_out")

  const guide = snapshot ? installGuide(snapshot) : null
  // Nothing is signed in to with a key: another one lets it in.
  const refused = byKey && status === "needs_sign_in" ? source : null
  const state = refused ? tStatus(shutOutBy(refused)) : undefined
  const refusedId = refused?.id
  const waits = unread && snapshot?.fix === "sign_in"
  const isOurs = refused !== null && keyIsOurs(refused)
  const action = useMemo<RowAction | null | undefined>(() => {
    if (guide) {
      return {
        label: tAction("install_guide"),
        onClick: () => void openUrl(guide),
      }
    }
    if (!refusedId) return waits ? null : undefined
    return isOurs
      ? {
          label: tAction("change_key"),
          onClick: () => changeKey(refusedId),
        }
      : null
  }, [guide, refusedId, waits, isOurs, changeKey, tAction])

  const error = instance ? errors[instance] : undefined
  const isBusy = instance !== null && busy.has(instance)
  const notice = useMemo(
    () =>
      blocked && !guideShown && snapshot && instance ? (
        <ComposerReadinessLine
          snapshot={snapshot}
          name={name}
          state={state}
          action={action}
          busy={isBusy}
          error={error}
          onFix={(which) => fix(instance, which)}
          onSetUp={() => {
            openWelcomePage({ agent: instance }).catch((err) =>
              toast.error(toErrorMessage(err))
            )
          }}
        />
      ) : null,
    [
      blocked,
      guideShown,
      snapshot,
      instance,
      name,
      state,
      action,
      isBusy,
      error,
      fix,
    ]
  )

  return {
    notice,
    dialogs,
    blocked,
    agentMissing,
    guided: guideShown,
    signInForModels: signedOut ? signIn : undefined,
  }
}

/** The line for a folder the user answered "Don't trust" to, or `null`. */
export function useComposerTrustNotice({
  contextKey,
  agentType,
  answering,
  error,
  errorCode,
  connectError,
}: {
  contextKey: string
  agentType: AgentType
  answering: boolean
  /** The connection's own error, and its code. */
  error: string | null
  errorCode: string | null | undefined
  /** Why the connect itself failed, in the backend's words. */
  connectError: string | null
}): ReactNode {
  const t = useTranslations("Folder.chat.acpConnections")
  const actions = useAcpActions()
  const path = connectError ? declinedTrustFolder(connectError) : null
  const message = answering
    ? null
    : errorCode === "workspace_trust_declined" && error
      ? error
      : path !== null
        ? t("backendErrors.workspaceTrustDeclined", {
            agent: getAgentLabel(agentType),
            path,
          })
        : null
  return useMemo(
    () =>
      message === null ? null : (
        <ComposerTrustLine
          message={message}
          onAskAgain={() => {
            // Connecting asks the folder's question again.
            actions.reconnect(contextKey).catch((err: unknown) => {
              console.error("[Composer] reconnect after a trust refusal:", err)
            })
          }}
        />
      ),
    [actions, contextKey, message]
  )
}
