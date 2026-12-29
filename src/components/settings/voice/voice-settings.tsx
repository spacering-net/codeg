"use client"

/**
 * The `/settings/voice` page: what turns speech into text (a model on this
 * machine, or a model provider), how the text is set right afterwards, the
 * microphone and shortcut of this device, and a place to try it all.
 *
 * The settings are those of where recognition runs — this desktop app, or
 * the server a browser is connected to — so a window on a remote workspace
 * shows its own computer's. That window's lists of model providers and
 * agents are the remote's, though, and would offer ones this computer does
 * not have: what picks from them is left out there.
 *
 * Everything saves as it is changed.
 */

import { useCallback, useEffect, useState } from "react"
import { useTranslations } from "next-intl"
import { Laptop, Loader2, RotateCw } from "lucide-react"

import { SettingNote } from "@/components/shared/setting-card"
import { SettingsError } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import { ScrollArea } from "@/components/ui/scroll-area"
import { toErrorMessage } from "@/lib/app-error"
import { isRemoteDesktopMode } from "@/lib/transport"
import { refreshVoice, useVoiceState } from "@/lib/voice/store"
import type { VoiceSettings, VoiceStatus } from "@/lib/voice/types"

import { CloudSection } from "./cloud-section"
import { EngineSection } from "./engine-section"
import { MicrophoneSection } from "./microphone-section"
import { ModelsSection } from "./models-section"
import { PolishSection } from "./polish-section"
import { TextSection } from "./text-section"
import { TryItSection } from "./try-it-section"

export function VoiceSettingsPage() {
  const t = useTranslations("VoiceSettings")
  const { settings, status } = useVoiceState()
  const [loadError, setLoadError] = useState<string | null>(null)

  const load = useCallback(
    () =>
      refreshVoice().then(
        () => setLoadError(null),
        (error: unknown) => setLoadError(toErrorMessage(error))
      ),
    []
  )
  useEffect(() => {
    void load()
  }, [load])

  return (
    <ScrollArea className="h-full">
      <div className="w-full space-y-4 p-3 md:p-4">
        <section className="space-y-1">
          <h1 className="text-sm font-semibold">{t("sectionTitle")}</h1>
          <p className="text-xs text-muted-foreground">
            {t("sectionDescription")}
          </p>
        </section>

        {settings && status ? (
          <VoiceSections settings={settings} status={status} />
        ) : loadError !== null ? (
          <>
            <SettingsError>
              {t("loadFailed")} {loadError}
            </SettingsError>
            <Button size="sm" variant="outline" onClick={() => void load()}>
              <RotateCw className="size-3.5" aria-hidden="true" />
              {t("retry")}
            </Button>
          </>
        ) : (
          <Loader2
            className="size-4 animate-spin text-muted-foreground"
            aria-hidden="true"
          />
        )}
      </div>
    </ScrollArea>
  )
}

function VoiceSections({
  settings,
  status,
}: {
  settings: VoiceSettings
  status: VoiceStatus
}) {
  const t = useTranslations("VoiceSettings")
  const remote = isRemoteDesktopMode()
  const { enabled, engine } = settings

  return (
    <>
      {remote ? (
        <SettingNote icon={Laptop}>
          {t("remoteWindow")} {t("remoteLimited")}
        </SettingNote>
      ) : null}
      <EngineSection settings={settings} status={status} />
      {/* One step after the other: on, then what recognizes, then the rest. */}
      {enabled && engine !== null ? (
        <>
          {engine === "local" ? (
            <ModelsSection settings={settings} status={status} />
          ) : (
            <CloudSection settings={settings} status={status} remote={remote} />
          )}
          <TextSection settings={settings} status={status} />
          {remote ? null : <PolishSection settings={settings} />}
          <MicrophoneSection />
          {/* Keyed: a trial recorded for this computer does not go on to the
              cloud when that is picked meanwhile. */}
          <TryItSection key={engine} settings={settings} status={status} />
        </>
      ) : null}
    </>
  )
}
