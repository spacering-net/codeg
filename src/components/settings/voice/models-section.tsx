"use client"

import { useState } from "react"
import { Cpu, Download, Loader2, Trash2 } from "lucide-react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import { recommendModel } from "@/components/chat/composer/voice/recommend-model"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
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
import { Badge } from "@/components/ui/badge"
import { BrowserLink } from "@/components/ui/browser-link"
import { Button } from "@/components/ui/button"
import { Progress } from "@/components/ui/progress"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { formatBytes } from "@/lib/harness/display"
import {
  voiceModelCancel,
  voiceModelDelete,
  voiceModelDownload,
} from "@/lib/voice/api"
import { refreshVoice } from "@/lib/voice/store"
import type { VoiceModel, VoiceSettings, VoiceStatus } from "@/lib/voice/types"

import { useSaveVoiceChange, useVoiceProblemText } from "./use-voice-settings"

const IDLE_MINUTES = [5, 15, 30, 60]

/** What a model is good for, by the family its id names. */
function hintKey(
  modelId: string
): "nanoHint" | "qwenHint" | "senseHint" | null {
  if (/qwen/i.test(modelId)) return "qwenHint"
  if (/sense/i.test(modelId)) return "senseHint"
  if (/nano|cohere/i.test(modelId)) return "nanoHint"
  return null
}

const BACKEND_NAMES: Record<string, string> = {
  cpu: "CPU",
  metal: "Metal",
  vulkan: "Vulkan",
}

export function ModelsSection({
  settings,
  status,
}: {
  settings: VoiceSettings
  status: VoiceStatus
}) {
  const t = useTranslations("VoiceSettings.local")
  const locale = useLocale()
  const save = useSaveVoiceChange()
  const { errorText } = useVoiceProblemText()
  const [busyId, setBusyId] = useState<string | null>(null)
  const [deleting, setDeleting] = useState<VoiceModel | null>(null)

  /** The models are only being tidied up while another engine is chosen. */
  const active = settings.engine === "local"
  const chosenId = settings.local.modelId
  const recommendedId = recommendModel(status, locale)

  const run = async (model: VoiceModel, call: () => Promise<unknown>) => {
    setBusyId(model.id)
    try {
      await call()
      // The state also comes as an event, but maybe after the button is back.
      await refreshVoice().catch(() => {})
    } catch (error) {
      toast.error(errorText(error))
    } finally {
      setBusyId(null)
    }
  }

  const choose = (model: VoiceModel) =>
    save((s) => ({ ...s, local: { ...s.local, modelId: model.id } }))

  const download = (model: VoiceModel) => {
    void run(model, () => voiceModelDownload(model.id))
    // Somebody who has no working model wants the one they are getting.
    const chosen = status.models.find((m) => m.id === chosenId)
    if (chosen?.state !== "ready" && chosenId !== model.id) void choose(model)
  }

  const idle = settings.local.idleMinutes
  const idleChoices = [...new Set([...IDLE_MINUTES, idle])]
    .filter((minutes) => minutes > 0)
    .sort((a, b) => a - b)

  return (
    <SettingsSection icon={Cpu} title={t("title")}>
      {!status.engineInstalled ? (
        <SettingsError>
          {process.env.NODE_ENV === "development"
            ? t("engineMissingDev")
            : t("engineMissing")}
        </SettingsError>
      ) : null}

      <SettingCard>
        {status.models.map((model) => (
          <ModelRow
            key={model.id}
            model={model}
            recommended={model.id === recommendedId}
            chosen={active && model.id === chosenId}
            selectable={active}
            backend={
              status.loaded?.modelId === model.id ? status.loaded.backend : null
            }
            // A model is no use without the engine.
            downloadable={status.engineInstalled}
            busy={busyId === model.id}
            onDownload={() => download(model)}
            onCancel={() => void run(model, () => voiceModelCancel(model.id))}
            onUse={() => void choose(model)}
            onDelete={() => setDeleting(model)}
          />
        ))}
      </SettingCard>

      {active ? (
        <SettingCard>
          <SettingRow
            title={t("gpu")}
            description={t("gpuHint")}
            htmlFor="voice-gpu"
            control={
              <Switch
                id="voice-gpu"
                checked={settings.local.gpu}
                onCheckedChange={(gpu) =>
                  void save((s) => ({ ...s, local: { ...s.local, gpu } }))
                }
              />
            }
          />
          <SettingRow
            title={t("idle")}
            description={t("idleHint")}
            htmlFor="voice-idle"
            control={
              <Select
                value={String(idle)}
                onValueChange={(value) =>
                  void save((s) => ({
                    ...s,
                    local: { ...s.local, idleMinutes: Number(value) },
                  }))
                }
              >
                <SelectTrigger
                  id="voice-idle"
                  size="sm"
                  className="w-40 bg-background"
                >
                  <SelectValue />
                </SelectTrigger>
                <SelectContent align="end">
                  {idleChoices.map((minutes) => (
                    <SelectItem key={minutes} value={String(minutes)}>
                      {t("idleMinutes", { count: minutes })}
                    </SelectItem>
                  ))}
                  <SelectItem value="0">{t("idleNever")}</SelectItem>
                </SelectContent>
              </Select>
            }
          />
        </SettingCard>
      ) : null}

      <AlertDialog
        open={deleting !== null}
        onOpenChange={(open) => {
          if (!open) setDeleting(null)
        }}
      >
        {deleting ? (
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>
                {t("deleteTitle", { model: deleting.name })}
              </AlertDialogTitle>
              <AlertDialogDescription>
                {t("deleteDescription", {
                  size: formatBytes(
                    deleting.state === "ready"
                      ? deleting.size
                      : deleting.received,
                    locale
                  ),
                })}
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel>{t("cancel")}</AlertDialogCancel>
              <AlertDialogAction
                onClick={() =>
                  void run(deleting, () => voiceModelDelete(deleting.id))
                }
              >
                {t("delete")}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        ) : null}
      </AlertDialog>
    </SettingsSection>
  )
}

function ModelRow({
  model,
  recommended,
  chosen,
  selectable,
  backend,
  downloadable,
  busy,
  onDownload,
  onCancel,
  onUse,
  onDelete,
}: {
  model: VoiceModel
  recommended: boolean
  chosen: boolean
  /** Offer to recognize with this one. */
  selectable: boolean
  /** What it runs on, while it is loaded. */
  backend: string | null
  downloadable: boolean
  busy: boolean
  onDownload: () => void
  onCancel: () => void
  onUse: () => void
  onDelete: () => void
}) {
  const t = useTranslations("VoiceSettings.local")
  const locale = useLocale()
  const { problemText } = useVoiceProblemText()
  const { state } = model
  const hint = hintKey(model.id)
  const facts = [
    t("size", { size: formatBytes(model.size, locale) }),
    t("languages", { count: model.languages.length }),
    ...(model.hotwords ? [t("knowsTerms")] : []),
    t("license", { license: model.license }),
  ]
  const underWay = state === "downloading" || state === "verifying"
  // An unfinished download is on the disk too.
  const deletable = state === "ready" || (!underWay && model.received > 0)

  return (
    <SettingRow
      title={
        <span className="flex flex-wrap items-center gap-1.5">
          {model.name}
          {recommended ? (
            <Badge variant="secondary">{t("recommended")}</Badge>
          ) : null}
          {chosen && state === "ready" ? <Badge>{t("inUse")}</Badge> : null}
        </span>
      }
      description={
        <>
          {hint ? <span className="block">{t(hint)}</span> : null}
          <span className="block">
            {facts.join(" · ")}
            {" · "}
            <BrowserLink
              href={model.sourceUrl}
              className="underline underline-offset-2 hover:text-foreground"
            >
              {t("source")}
            </BrowserLink>
          </span>
          {backend ? (
            <span className="block">
              {t("runningOn", { backend: BACKEND_NAMES[backend] ?? backend })}
            </span>
          ) : null}
        </>
      }
      control={
        <div className="flex items-center gap-1">
          {underWay ? (
            <Button
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={onCancel}
            >
              {t("cancel")}
            </Button>
          ) : state === "ready" ? (
            selectable && !chosen ? (
              <Button size="sm" variant="outline" onClick={onUse}>
                {t("use")}
              </Button>
            ) : null
          ) : (
            <Button
              size="sm"
              variant={recommended ? "default" : "outline"}
              disabled={busy || !downloadable}
              onClick={onDownload}
            >
              <Download className="size-3.5" aria-hidden="true" />
              {state === "failed" ? t("retry") : t("download")}
            </Button>
          )}
          {deletable ? (
            <Button
              size="icon-sm"
              variant="ghost"
              disabled={busy}
              onClick={onDelete}
              aria-label={t("deleteTitle", { model: model.name })}
              title={t("delete")}
            >
              <Trash2 className="size-3.5" aria-hidden="true" />
            </Button>
          ) : null}
        </div>
      }
    >
      {state === "downloading" ? (
        <div className="space-y-1">
          <Progress
            value={
              model.size > 0
                ? Math.min(100, (model.received / model.size) * 100)
                : 0
            }
            className="h-1.5"
            aria-label={model.name}
          />
          <p className="text-xs text-muted-foreground tabular-nums">
            {t("downloading", {
              received: formatBytes(model.received, locale),
              total: formatBytes(model.size, locale),
            })}
          </p>
        </div>
      ) : state === "verifying" ? (
        <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
          {t("verifying")}
        </p>
      ) : state === "failed" ? (
        <p role="alert" className="text-xs leading-5 text-destructive">
          {problemText(model.error ?? "internal")}
        </p>
      ) : null}
    </SettingRow>
  )
}
