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
  readinessStatus,
  type ReadinessStatus,
} from "@/components/agents/readiness-row"
import { useAgentInstanceChoices } from "@/components/agents/instance-picker"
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
import type { AgentType } from "@/lib/types"
import { copyTextToClipboard } from "@/lib/utils"

type ReadinessT = ReturnType<typeof useTranslations<"AgentReadiness">>
type Format = ReturnType<typeof useFormatter>

const COPIED_RESET_MS = 2000

/** An account's state in the words its readiness row uses. */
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
      if (snapshot.version && snapshot.min_version) {
        return t("status.tooOldNeeds", {
          version: snapshot.version,
          min: snapshot.min_version,
        })
      }
      return snapshot.version
        ? t("status.tooOld", { version: snapshot.version })
        : t("status.tooOldNoVersion")
    case "needs_runtime":
      return t("status.needsRuntime")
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

function fixLabel(t: ReadinessT, fix: ReadinessFix | undefined): string | null {
  switch (fix) {
    case "enable":
      return t("fix.enable")
    case "install":
      return t("fix.install")
    case "install_runtime":
      return t("fix.installRuntime")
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

/** The readiness of the account a composer is set to, when it can't start:
 *  one line in its readiness row's words, with the action that fixes it. */
export function ComposerReadinessLine({
  snapshot,
  name,
  busy = false,
  error,
  onFix,
  onSetUp,
}: {
  snapshot: ReadinessSnapshot
  name: string
  busy?: boolean
  error?: string | null
  onFix: (fix: ReadinessFix) => void
  /** Opens the guided setup at this account. */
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
  const label = fixLabel(t, fix)
  const command =
    status === "too_old" ? (snapshot.update_command ?? null) : null
  return (
    <NoticeLine
      slot="composer-readiness"
      moving={moving}
      text={tn("agentStatus", {
        agent: name,
        status: statusLabel(t, format, status, snapshot),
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
      {fix && label ? (
        <Button
          type="button"
          size="xs"
          disabled={busy}
          onClick={() => onFix(fix)}
        >
          {busy ? <Loader2 className="animate-spin" aria-hidden /> : null}
          {status === "install_failed" ? t("retry") : label}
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
  /** The account the composer is set to; `null` for none (no agent on). */
  instance: AgentInstanceId | null
  agentType: AgentType
  /** Read while the surface is the one in use. */
  enabled: boolean
  /** The agent is answering here: whatever is said of it since, it can run. */
  answering: boolean
  /** The new-conversation screen, where the agent guide may already show
   *  every agent's row. */
  welcome: boolean
  /** The account became ready while this was up: connect to it. */
  onReady: () => void
}

export interface ComposerReadiness {
  /** The line over the composer, or `null`. */
  notice: ReactNode
  /** The fixes' dialogs. Rendered once by the surface, outside the composer:
   *  one stays open whatever becomes of the line. */
  dialogs: ReactNode
  /** The account can't start as it is. */
  blocked: boolean
  /** Its models are listed only once signed in, which this opens. */
  signInForModels: (() => void) | undefined
}

/** Why the composer's account can't run, told and fixed in place. */
export function useComposerReadiness({
  instance,
  agentType,
  enabled,
  answering,
  welcome,
  onReady,
}: UseComposerReadinessOptions): ComposerReadiness {
  const setup = useAgentSetup({ enabled: enabled && instance !== null })
  const { fix, busy, errors, snapshots, dialogs } = setup
  const snapshot =
    snapshots?.find((candidate) => candidate.instance === instance) ?? null
  const choices = useAgentInstanceChoices(agentType, instance)
  const held = choices.shown
    ? choices.options.find((choice) => choice.id === choices.selected)
    : undefined
  const name =
    held && !held.isDefault && !held.removed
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
  // `checking` passes on its own and settles into one of the others.
  const blocked =
    snapshot !== null && !ready && !answering && status !== "checking"

  const onReadyRef = useRef(onReady)
  useEffect(() => {
    onReadyRef.current = onReady
  }, [onReady])
  // The account last seen unable to start, so only its own recovery counts:
  // not a switch to an account that is ready already.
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
  const signedOut =
    snapshot !== null &&
    (status === "needs_sign_in" || snapshot.auth === "signed_out")

  const error = instance ? errors[instance] : undefined
  const isBusy = instance !== null && busy.has(instance)
  const notice = useMemo(
    () =>
      blocked && !guideShown && snapshot && instance ? (
        <ComposerReadinessLine
          snapshot={snapshot}
          name={name}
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
    [blocked, guideShown, snapshot, instance, name, isBusy, error, fix]
  )

  return {
    notice,
    dialogs,
    blocked,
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
