"use client"

import { useState, type ReactNode } from "react"
import { Cloud, HardDrive } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  PopoverDescription,
  PopoverHeader,
  PopoverTitle,
} from "@/components/ui/popover"
import { Progress } from "@/components/ui/progress"
import { SyncedSpinner } from "@/components/ui/synced-spinner"
import { formatBytes } from "@/lib/harness/display"
import { isDesktop } from "@/lib/transport"
import { voiceErrorCode, voiceModelCancel } from "@/lib/voice/api"
import { micProblemNow } from "@/lib/voice/capture"
import { useVoiceState } from "@/lib/voice/store"
import type {
  VoiceErrorCode,
  VoiceModel,
  VoiceProblem,
  VoiceSettings,
  VoiceStatus,
} from "@/lib/voice/types"

import { chooseModel, downloadAndChoose } from "./choose-model"
import { openVoiceSettings, problemKey } from "./problem"
import { recommendModel } from "./recommend-model"

/** The one model to show: what is here or on its way before what would have
 *  to be downloaded. */
function offeredModel(
  status: VoiceStatus,
  settings: VoiceSettings,
  locale: string
): VoiceModel | null {
  const byId = (id: string | null) =>
    status.models.find((model) => model.id === id)
  const chosen = byId(settings.local.modelId)
  if (chosen?.state === "ready") return chosen
  const coming = status.models.find(
    ({ state }) => state === "downloading" || state === "verifying"
  )
  if (coming) return coming
  const recommended = byId(recommendModel(status, locale))
  if (recommended?.state === "ready") return recommended
  return (
    status.models.find(({ state }) => state === "ready") ??
    chosen ??
    recommended ??
    null
  )
}

/** What the panel itself is the answer to. */
const ANSWERED_HERE: ReadonlySet<VoiceProblem> = new Set<VoiceProblem>([
  "not_configured",
  "engine_missing",
  "model_missing",
])

/** The first-use panel: what turns speech into text. */
export function VoiceSetup({ onClose }: { onClose: () => void }) {
  const t = useTranslations("Voice")
  const locale = useLocale()
  const { settings, status } = useVoiceState()

  // With a microphone that cannot work, nothing here helps.
  const found = micProblemNow() ?? status?.problem ?? null
  const problem = found && !ANSWERED_HERE.has(found) ? found : null

  const toSettings = () => {
    openVoiceSettings()
    onClose()
  }

  if (!settings || !status) {
    return (
      <>
        <Header />
        <SyncedSpinner className="mx-auto size-5 text-muted-foreground" />
      </>
    )
  }

  if (status.ready) {
    return (
      <>
        <Header />
        <p role="status">{t("setup.ready")}</p>
        {problem ? <Problem problem={problem} /> : null}
        <SettingsLink onClick={toSettings} />
      </>
    )
  }

  const model = offeredModel(status, settings, locale)
  const server = !isDesktop()
  return (
    <>
      <Header />
      {problem ? <Problem problem={problem} /> : null}
      <Choice
        icon={<HardDrive className="size-4" />}
        title={t(server ? "setup.localServer" : "setup.local")}
        badge={
          status.engineInstalled &&
          model !== null &&
          model.id === recommendModel(status, locale)
            ? t("setup.recommended")
            : null
        }
      >
        {status.engineInstalled && model ? (
          // Another model, another download: nothing carried over.
          <LocalModel key={model.id} model={model} server={server} />
        ) : (
          <p className="text-muted-foreground">{t("setup.localMissing")}</p>
        )}
      </Choice>
      <Choice icon={<Cloud className="size-4" />} title={t("setup.cloud")}>
        <p className="text-muted-foreground">{t("setup.cloudHint")}</p>
        <Button
          type="button"
          size="sm"
          variant={status.engineInstalled ? "outline" : "default"}
          className="self-start"
          onClick={toSettings}
        >
          {t("setup.cloudSetUp")}
        </Button>
      </Choice>
      <SettingsLink onClick={toSettings} />
    </>
  )
}

function Header() {
  const t = useTranslations("Voice.setup")
  return (
    <PopoverHeader>
      <PopoverTitle>{t("title")}</PopoverTitle>
      <PopoverDescription>{t("description")}</PopoverDescription>
    </PopoverHeader>
  )
}

function SettingsLink({ onClick }: { onClick: () => void }) {
  const t = useTranslations("Voice.setup")
  return (
    <Button
      type="button"
      variant="link"
      size="sm"
      className="h-auto self-start px-0"
      onClick={onClick}
    >
      {t("openSettings")}
    </Button>
  )
}

function Problem({ problem }: { problem: VoiceProblem }) {
  const t = useTranslations("Voice.errors")
  return (
    <p role="alert" className="text-destructive">
      {t(problemKey(problem))}
    </p>
  )
}

function Choice({
  icon,
  title,
  badge,
  children,
}: {
  icon: ReactNode
  title: string
  badge?: string | null
  children: ReactNode
}) {
  return (
    <section className="flex flex-col gap-2 rounded-xl border border-border p-3">
      <h3 className="flex items-center gap-2 font-medium">
        {icon}
        {title}
        {badge ? (
          <Badge variant="secondary" className="ms-auto">
            {badge}
          </Badge>
        ) : null}
      </h3>
      {children}
    </section>
  )
}

function LocalModel({ model, server }: { model: VoiceModel; server: boolean }) {
  const t = useTranslations("Voice")
  const tSettings = useTranslations("VoiceSettings")
  const locale = useLocale()
  const [busy, setBusy] = useState(false)
  /** The download did not even start. */
  const [refused, setRefused] = useState<VoiceErrorCode | null>(null)

  const download = async () => {
    setBusy(true)
    setRefused(null)
    try {
      await downloadAndChoose(model.id)
    } catch (error) {
      setRefused(voiceErrorCode(error) ?? "network")
    } finally {
      setBusy(false)
    }
  }
  const choose = async () => {
    setBusy(true)
    try {
      await chooseModel(model.id)
    } catch {
      toast.error(tSettings("saveFailed"))
    } finally {
      setBusy(false)
    }
  }

  const hint = (
    <p className="text-muted-foreground">
      {t(server ? "setup.localServerHint" : "setup.localHint", {
        model: model.name,
        size: formatBytes(model.size, locale),
      })}
    </p>
  )

  if (model.state === "ready") {
    return (
      <>
        <p className="text-muted-foreground">
          {t("setup.localReady", { model: model.name })}
        </p>
        <Button
          type="button"
          size="sm"
          className="self-start"
          disabled={busy}
          onClick={() => void choose()}
        >
          {t("setup.useIt")}
        </Button>
      </>
    )
  }

  if (model.state === "downloading" || model.state === "verifying") {
    const verifying = model.state === "verifying"
    const label = verifying
      ? t("setup.verifying")
      : t("setup.downloading", {
          received: formatBytes(model.received, locale),
          total: formatBytes(model.size, locale),
        })
    return (
      <>
        {hint}
        <Progress
          aria-label={label}
          value={
            verifying || model.size <= 0
              ? 100
              : Math.min(100, (model.received / model.size) * 100)
          }
        />
        <div className="flex min-h-8 items-center justify-between gap-2">
          <span className="text-xs text-muted-foreground tabular-nums">
            {label}
          </span>
          {verifying ? null : (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => {
                voiceModelCancel(model.id).catch((error: unknown) => {
                  console.warn("[voice] could not cancel the download:", error)
                })
              }}
            >
              {t("setup.cancelDownload")}
            </Button>
          )}
        </div>
      </>
    )
  }

  const failure =
    refused ?? (model.state === "failed" ? (model.error ?? "internal") : null)
  return (
    <>
      {hint}
      {failure ? <Problem problem={failure} /> : null}
      <Button
        type="button"
        size="sm"
        className="self-start"
        disabled={busy}
        onClick={() => void download()}
      >
        {t(failure ? "setup.retryDownload" : "setup.download")}
      </Button>
    </>
  )
}
