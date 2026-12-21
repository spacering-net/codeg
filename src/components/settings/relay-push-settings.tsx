"use client"

/**
 * Push to this device — for the app inside a relay Shell, where the Host can
 * reach the device through its browser's push service even with the page
 * closed, and for the Codeg mobile app, which takes native pushes through
 * Codeg's push gateway. Sits beside the desktop-notification section because
 * in the Shell the two divide the same events between them: while push is
 * on, the events it carries no longer raise the page's own notification (see
 * `relayPushHandles`).
 *
 * In the Shell the switch subscribes its service worker and hands the
 * subscription to the Host. In the Codeg app (`isNativeShell`) Web Push is
 * not offered: the switch asks the app (`setNativePush`), which holds the
 * keys and subscribes the phone itself, and is shown only when the app lists
 * `push` among its features. Either way the rest edits what the Host keeps
 * for this device. Unlike the neighbouring sections nothing here lives in
 * localStorage: the Host decides what to push, so the Host's answer (and,
 * in the app, the app's switch) is what the controls show.
 */

import { useCallback, useEffect, useState } from "react"
import { useLocale, useTranslations } from "next-intl"
import {
  AlertTriangle,
  CheckCircle2,
  EyeOff,
  Info,
  ListChecks,
  Loader2,
  Send,
  Smartphone,
} from "lucide-react"
import { toast } from "sonner"

import { useNotifyEventLabel } from "@/components/settings/notify-event-labels"
import {
  SettingCard,
  SettingNote,
  SettingRow,
} from "@/components/shared/setting-card"
import {
  SettingsError,
  SettingsSection,
} from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { Switch } from "@/components/ui/switch"
import { toErrorMessage } from "@/lib/app-error"
import {
  NativePushError,
  fetchNativePush,
  hasNativeFeature,
  setNativePush,
  subscribeNativeEvents,
  type NativePushState,
} from "@/lib/native-shell"
import { isRelayEmbedded } from "@/lib/relay/embedded"
import {
  getPushStatus,
  sendTestPush,
  updatePushSettings,
  type PushStatus,
  type PushTestResult,
} from "@/lib/relay/push-api"
import {
  PUSH_EVENT_IDS,
  isPushEventId,
  type PushEventId,
} from "@/lib/relay/push-state"
import {
  PushSetupError,
  disablePush,
  enablePush,
  pushSupported,
} from "@/lib/relay/push-subscription"
import { isNativeShell } from "@/lib/transport/detect"

/** iPhone and iPad (iPadOS says it is a Mac, one with a touch screen). */
function isAppleMobile(): boolean {
  if (typeof navigator === "undefined") return false
  return (
    /iPhone|iPad|iPod/i.test(navigator.userAgent) ||
    (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1)
  )
}

/**
 * What the section can offer here: the switch, where push works (`native`:
 * through the Codeg app); inside the relay Shell without the Push API, why
 * not — on iOS that means the page is not on the Home Screen yet (Safari
 * gives push only to a web app added there), which the person can fix;
 * nothing outside the Shell, nor in an app that offers no push.
 */
type PushAvailability =
  | "supported"
  | "native"
  | "homeScreen"
  | "unsupported"
  | "none"

/** Outside the Codeg app; there, `hasNativeFeature("push")` decides. */
function pushAvailability(): PushAvailability {
  if (pushSupported()) return "supported"
  if (typeof window === "undefined" || !isRelayEmbedded()) return "none"
  return isAppleMobile() ? "homeScreen" : "unsupported"
}

const SETUP_ERROR_KEYS = {
  permission_denied: "permissionDenied",
  permission_dismissed: "permissionDismissed",
  no_service_worker: "noServiceWorker",
} as const

/** Whether the switch shows push as on. An expired subscription delivers
 *  nothing, so it shows off, and turning it on subscribes afresh. */
function pushOn(status: PushStatus | null): boolean {
  return status !== null && status.subscribed && !status.expired
}

function pushEvents(status: PushStatus | null): PushEventId[] {
  return (status?.events ?? []).filter(isPushEventId)
}

/** The failure worth showing: one the push service has not since recovered
 *  from, or the expiry that stops every push. */
function standingFailure(
  status: PushStatus | null
): { at: number | null; message: string | null } | null {
  if (!status) return null
  if (status.expired) {
    return { at: status.lastError?.at ?? null, message: null }
  }
  const error = status.lastError
  if (!error) return null
  if (status.lastOkAt !== null && status.lastOkAt >= error.at) return null
  return { at: error.at, message: error.message }
}

/** The message keys for the app's refusals (`{"error": code}`). */
const NATIVE_ERROR_KEYS = {
  permission_denied: "nativePermissionDenied",
  unsupported: "nativeUnsupported",
  no_token: "nativeNoToken",
  rate_limited: "nativeRateLimited",
  bad_token: "nativeGatewayFailed",
  gateway: "nativeGatewayFailed",
} as const

/** The message key for the app's refusal, or null for a code with none (it
 *  is shown as it came). */
export function nativeFailureKey(
  reason: string
): (typeof NATIVE_ERROR_KEYS)[keyof typeof NATIVE_ERROR_KEYS] | null {
  return Object.prototype.hasOwnProperty.call(NATIVE_ERROR_KEYS, reason)
    ? NATIVE_ERROR_KEYS[reason as keyof typeof NATIVE_ERROR_KEYS]
    : null
}

export function RelayPushSettingsSection() {
  const t = useTranslations("RelayPushSettings")
  const locale = useLocale()
  const eventLabel = useNotifyEventLabel()

  // Decided after mount: the static export renders without a browser, and
  // whether this frame sits in a Shell with the Push API, or in an app that
  // pushes, is only known there.
  const [availability, setAvailability] = useState<PushAvailability>("none")
  const native = availability === "native"
  const supported = availability === "supported" || native
  const [status, setStatus] = useState<PushStatus | null>(null)
  const [nativeState, setNativeState] = useState<NativePushState | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [switching, setSwitching] = useState(false)
  const [saving, setSaving] = useState(false)
  const [testing, setTesting] = useState(false)
  const [testResult, setTestResult] = useState<
    { ok: true } | { ok: false; reason: string } | null
  >(null)

  useEffect(() => {
    if (isNativeShell()) {
      // The app pushes, never the WebView: its Web Push is not offered.
      let live = true
      void hasNativeFeature("push").then((offered) => {
        if (live && offered) setAvailability("native")
      })
      return () => {
        live = false
      }
    }
    // eslint-disable-next-line react-hooks/set-state-in-effect -- browser-only read after mount, keeps the static export hydration-safe
    setAvailability(pushAvailability())
  }, [])

  // The app's switch and the system's permission, read again whenever the
  // app comes back to the front: the person may have changed the
  // permission in the system's settings meanwhile.
  useEffect(() => {
    if (!native) return
    let live = true
    const refreshNative = () => {
      fetchNativePush()
        .then((next) => {
          if (live) setNativeState(next)
        })
        .catch((err: unknown) => {
          if (live) setLoadError(toErrorMessage(err))
        })
    }
    refreshNative()
    const unsubscribe = subscribeNativeEvents((event) => {
      if (event !== "resumed") return
      refreshNative()
      getPushStatus()
        .then((next) => {
          if (live) setStatus(next)
        })
        .catch(() => {
          // What was shown stays; the next change reads it again.
        })
    })
    return () => {
      live = false
      unsubscribe()
    }
  }, [native])

  useEffect(() => {
    if (!supported) return
    let cancelled = false
    getPushStatus()
      .then((next) => {
        if (cancelled) return
        setStatus(next)
        setLoadError(null)
      })
      .catch((err: unknown) => {
        if (!cancelled) setLoadError(toErrorMessage(err))
      })
    return () => {
      cancelled = true
    }
  }, [supported])

  const formatTime = useCallback(
    (at: number) =>
      new Intl.DateTimeFormat(locale, {
        dateStyle: "medium",
        timeStyle: "short",
      }).format(new Date(at)),
    [locale]
  )

  const onToggle = useCallback(
    (enabled: boolean) => {
      setSwitching(true)
      setTestResult(null)
      if (native) {
        // The app asks the system for permission and subscribes this phone
        // with the computer itself; the answer is the computer's status.
        void setNativePush(enabled)
          .then((next) => {
            setStatus(next)
            setLoadError(null)
          })
          .catch((err: unknown) => {
            let description: string
            if (err instanceof NativePushError) {
              const key = nativeFailureKey(err.reason)
              description = key ? t(key) : err.reason
            } else {
              description = toErrorMessage(err)
            }
            toast.error(enabled ? t("enableFailed") : t("disableFailed"), {
              description,
            })
          })
          .then(() => fetchNativePush())
          .then(setNativeState)
          .catch(() => {
            // The switch keeps what it showed; the app's next resume reads
            // it again.
          })
          .finally(() => setSwitching(false))
        return
      }
      // Started synchronously inside the switch's click: the permission
      // prompt `enablePush` raises first needs the user's activation.
      const action = enabled
        ? enablePush({
            events:
              pushEvents(status).length > 0
                ? pushEvents(status)
                : [...PUSH_EVENT_IDS],
            hideContent: status?.hideContent ?? false,
            renew: status?.expired ?? false,
          })
        : disablePush()
      void action
        .then((next) => {
          setStatus(next)
          setLoadError(null)
        })
        .catch((err: unknown) => {
          const description =
            err instanceof PushSetupError
              ? t(SETUP_ERROR_KEYS[err.code])
              : toErrorMessage(err)
          toast.error(enabled ? t("enableFailed") : t("disableFailed"), {
            description,
          })
        })
        .finally(() => setSwitching(false))
    },
    [native, status, t]
  )

  const saveSettings = useCallback(
    async (events: PushEventId[], hideContent: boolean) => {
      setSaving(true)
      try {
        setStatus(await updatePushSettings({ events, hideContent }))
      } catch (err) {
        toast.error(t("saveFailed"), { description: toErrorMessage(err) })
      } finally {
        setSaving(false)
      }
    },
    [t]
  )

  const failureReason = useCallback(
    (result: PushTestResult): string => {
      if (result.error && result.status !== null) {
        return `${result.error} (${result.status})`
      }
      if (result.error) return result.error
      if (result.status !== null) {
        return t("statusOnly", { status: result.status })
      }
      return t("networkError")
    },
    [t]
  )

  const onSendTest = useCallback(async () => {
    setTesting(true)
    setTestResult(null)
    try {
      const result = await sendTestPush()
      setTestResult(
        result.ok ? { ok: true } : { ok: false, reason: failureReason(result) }
      )
    } catch (err) {
      setTestResult({ ok: false, reason: toErrorMessage(err) })
    } finally {
      setTesting(false)
    }
    // The Host records the outcome as the last success or failure.
    try {
      setStatus(await getPushStatus())
    } catch {
      // The result above already says how the test went.
    }
  }, [failureReason])

  if (availability === "none") return null
  if (!supported) {
    return (
      <SettingsSection
        icon={Smartphone}
        title={t("title")}
        description={t("description")}
      >
        <SettingNote icon={Info}>
          {availability === "homeScreen"
            ? t("homeScreenRequired")
            : t("unsupported")}
        </SettingNote>
      </SettingsSection>
    )
  }

  const on = pushOn(status)
  const events = pushEvents(status)
  const hideContent = status?.hideContent ?? false
  const failure = standingFailure(status)
  // The app renews an expired subscription by itself the next time it
  // opens this computer; a browser needs the person to turn push on again.
  const expiredText = native ? t("nativeExpired") : t("expired")
  const permission = nativeState?.permission ?? null
  // In the app the switch is the app's: it stays on while the system has
  // notifications off (the app unsubscribes meanwhile and subscribes again
  // once they are back).
  const switchOn = native ? (nativeState?.enabled ?? false) : on
  const switchReady = native
    ? nativeState !== null &&
      (permission !== "unsupported" || nativeState.enabled)
    : status !== null

  return (
    <SettingsSection
      icon={Smartphone}
      title={t("title")}
      description={native ? t("nativeDescription") : t("description")}
      htmlFor="relay-push-enabled"
      control={
        <Switch
          id="relay-push-enabled"
          aria-label={t("title")}
          checked={switchOn}
          disabled={!switchReady || switching}
          onCheckedChange={onToggle}
        />
      }
    >
      {loadError !== null && (
        <SettingsError>{t("loadFailed", { error: loadError })}</SettingsError>
      )}

      {native && permission === "unsupported" && (
        <SettingNote icon={Info}>{t("nativeUnsupported")}</SettingNote>
      )}

      {native && permission === "denied" && switchOn && (
        <div
          role="status"
          className="flex gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs leading-5 text-amber-700 dark:text-amber-400"
        >
          <span className="flex h-5 shrink-0 items-center">
            <AlertTriangle className="size-3.5" aria-hidden="true" />
          </span>
          <span className="min-w-0 break-words">
            {t("nativePermissionDenied")}
          </span>
        </div>
      )}

      {failure && (
        <div
          role="status"
          className="flex gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs leading-5 text-amber-700 dark:text-amber-400"
        >
          <span className="flex h-5 shrink-0 items-center">
            <AlertTriangle className="size-3.5" aria-hidden="true" />
          </span>
          <span className="min-w-0 break-words">
            {failure.message === null && failure.at === null
              ? expiredText
              : t("lastFailure", {
                  time: failure.at === null ? "" : formatTime(failure.at),
                  reason: failure.message ?? expiredText,
                })}
          </span>
        </div>
      )}

      {on && (
        <SettingCard>
          <SettingRow
            icon={ListChecks}
            title={t("eventsTitle")}
            description={t("eventsHint")}
          >
            <div className="space-y-1.5">
              {PUSH_EVENT_IDS.map((eventId) => {
                const label = eventLabel(eventId)
                return (
                  <div
                    key={eventId}
                    className="flex items-center justify-between gap-3 rounded-lg border border-border/70 bg-background px-3 py-2"
                  >
                    <span className="min-w-0 truncate text-sm">{label}</span>
                    <Switch
                      className="shrink-0"
                      checked={events.includes(eventId)}
                      disabled={saving}
                      aria-label={label}
                      onCheckedChange={(checked) =>
                        void saveSettings(
                          PUSH_EVENT_IDS.filter((id) =>
                            id === eventId ? checked : events.includes(id)
                          ),
                          hideContent
                        )
                      }
                    />
                  </div>
                )
              })}
            </div>
          </SettingRow>

          <SettingRow
            icon={EyeOff}
            title={t("hideContent")}
            description={t("hideContentHint")}
            htmlFor="relay-push-hide-content"
            control={
              <Switch
                id="relay-push-hide-content"
                checked={hideContent}
                disabled={saving}
                onCheckedChange={(checked) =>
                  void saveSettings(events, checked)
                }
              />
            }
          />

          <SettingRow
            icon={Send}
            title={t("testTitle")}
            description={t("testHint")}
          >
            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="bg-background"
                disabled={testing}
                onClick={() => void onSendTest()}
              >
                {testing ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Send className="h-3.5 w-3.5" />
                )}
                {t("sendTest")}
              </Button>
              {testResult?.ok === true && (
                <span
                  role="status"
                  className="flex items-center gap-1.5 text-xs text-muted-foreground"
                >
                  <CheckCircle2
                    className="size-3.5 text-emerald-600 dark:text-emerald-400"
                    aria-hidden="true"
                  />
                  {t("testOk")}
                </span>
              )}
              {testResult?.ok === false && (
                <span role="status" className="text-xs text-destructive">
                  {t("testFailed", { reason: testResult.reason })}
                </span>
              )}
            </div>
          </SettingRow>
        </SettingCard>
      )}

      <SettingNote icon={Info}>
        {native ? t("nativeLimitations") : t("limitations")}
      </SettingNote>
    </SettingsSection>
  )
}
