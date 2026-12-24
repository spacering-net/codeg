"use client"

import { useEffect, useState } from "react"
import { Mic } from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"

import { useSettingsNavigate } from "@/components/settings/remote-access/settings-navigation"
import { SettingCard, SettingRow } from "@/components/shared/setting-card"
import { SettingsSection } from "@/components/shared/settings-section"
import { Button } from "@/components/ui/button"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useIsMac } from "@/hooks/use-is-mac"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { toErrorMessage } from "@/lib/app-error"
import { formatShortcutLabel } from "@/lib/keyboard-shortcuts"
import { isDesktop } from "@/lib/transport"
import { voiceMicPermission, voiceOpenMicSettings } from "@/lib/voice/api"
import {
  listMicrophones,
  MicError,
  micProblemNow,
  type Microphone,
} from "@/lib/voice/capture"
import { matchMicrophone } from "@/lib/voice/capture/devices"
import {
  useVoiceDevicePrefs,
  writeVoiceDevicePrefs,
  type VoiceShortcutMode,
} from "@/lib/voice/device-prefs"
import type { MicProblem } from "@/lib/voice/types"

import { useVoiceProblemText } from "./use-voice-settings"

const SYSTEM_DEFAULT = "default"

const SHORTCUT_MODES: {
  mode: VoiceShortcutMode
  label: "shortcutModeAuto" | "shortcutModeHold" | "shortcutModeToggle"
}[] = [
  { mode: "auto", label: "shortcutModeAuto" },
  { mode: "hold", label: "shortcutModeHold" },
  { mode: "toggle", label: "shortcutModeToggle" },
]

interface Microphones {
  /** None as long as the browser does not name them. */
  devices: Microphone[]
  problem: MicProblem | null
}

/** Never prompts without `request`. */
async function readMicrophones(request: boolean): Promise<Microphones> {
  const none = (problem: MicProblem): Microphones => ({ devices: [], problem })
  const known = micProblemNow()
  if (known) return none(known)
  try {
    if (!request) {
      const permission = await voiceMicPermission(false).catch(() => null)
      if (permission === "denied") return none("mic_denied")
    }
    const devices = await listMicrophones({ request })
    return request && devices.length === 0
      ? none("mic_missing")
      : { devices, problem: null }
  } catch (error) {
    return none(error instanceof MicError ? error.problem : "mic_busy")
  }
}

export function MicrophoneSection() {
  const t = useTranslations("VoiceSettings.microphone")
  const phone = useMobileUi()

  return (
    <SettingsSection
      icon={Mic}
      title={phone ? t("device") : t("title")}
      description={t("deviceNote")}
    >
      <SettingCard>
        <DeviceRow />
        {/* A phone has no keys to hold. */}
        {phone ? null : <ShortcutRow />}
      </SettingCard>
    </SettingsSection>
  )
}

function DeviceRow() {
  const t = useTranslations("VoiceSettings.microphone")
  const { problemText } = useVoiceProblemText()
  const { mic } = useVoiceDevicePrefs()
  /** `null` until read. */
  const [found, setFound] = useState<Microphones | null>(null)
  const [asking, setAsking] = useState(false)

  useEffect(() => {
    let current = true
    const read = () =>
      void readMicrophones(false).then((next) => {
        if (!current) return
        // Safari and Firefox name them only while one is open: what they
        // said when asked for the microphone is still the best there is.
        setFound((prev) =>
          prev?.devices.length && !next.problem && next.devices.length === 0
            ? prev
            : next
        )
      })
    read()
    // Back from the system's settings, where it may have been allowed.
    window.addEventListener("focus", read)
    // Absent on a plain http page.
    const media = navigator.mediaDevices as MediaDevices | undefined
    media?.addEventListener?.("devicechange", read)
    return () => {
      current = false
      window.removeEventListener("focus", read)
      media?.removeEventListener?.("devicechange", read)
    }
  }, [])

  const allow = async () => {
    setAsking(true)
    setFound(await readMicrophones(true))
    setAsking(false)
  }

  const devices = found?.devices ?? []
  const problem = found?.problem ?? null
  const named = devices.length > 0
  const matched = mic ? matchMicrophone(devices, mic) : null
  const value = mic ? (matched ?? mic.deviceId) : SYSTEM_DEFAULT
  const mayAllow =
    found !== null && !named && (problem === null || problem === "mic_denied")

  return (
    <SettingRow
      title={t("device")}
      htmlFor="voice-microphone"
      control={
        <Select
          value={value}
          onValueChange={(id) => {
            const device = devices.find((d) => d.deviceId === id)
            if (device) writeVoiceDevicePrefs({ mic: device })
            else if (id === SYSTEM_DEFAULT) writeVoiceDevicePrefs({ mic: null })
          }}
        >
          <SelectTrigger
            id="voice-microphone"
            size="sm"
            className="w-52 bg-background"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent align="end">
            <SelectItem value={SYSTEM_DEFAULT}>{t("deviceDefault")}</SelectItem>
            {devices.map(({ deviceId, label }) => (
              <SelectItem key={deviceId} value={deviceId}>
                {label}
              </SelectItem>
            ))}
            {mic && !matched ? (
              <SelectItem value={value}>
                {/* Without names there is no telling whether it is here. */}
                {named ? t("deviceMissing", { name: mic.label }) : mic.label}
              </SelectItem>
            ) : null}
          </SelectContent>
        </Select>
      }
    >
      {problem ? (
        <p role="alert" className="text-xs leading-5 text-destructive">
          {problemText(problem)}
        </p>
      ) : null}
      {mayAllow ? (
        <div className="flex flex-wrap gap-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={asking}
            onClick={() => void allow()}
          >
            {t("allow")}
          </Button>
          {problem === "mic_denied" && isDesktop() ? (
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() =>
                void voiceOpenMicSettings().catch((error: unknown) => {
                  toast.error(toErrorMessage(error))
                })
              }
            >
              {t("openSystemSettings")}
            </Button>
          ) : null}
        </div>
      ) : null}
    </SettingRow>
  )
}

function ShortcutRow() {
  const t = useTranslations("VoiceSettings.microphone")
  const navigate = useSettingsNavigate()
  const isMac = useIsMac()
  const { shortcuts } = useShortcutSettings()
  const { shortcutMode } = useVoiceDevicePrefs()

  return (
    <SettingRow
      title={
        <>
          {t("shortcutMode")}
          <kbd className="rounded border border-border bg-muted px-1.5 py-0.5 font-sans text-2xs">
            {formatShortcutLabel(shortcuts.voice_input, isMac)}
          </kbd>
        </>
      }
      description={shortcutMode === "auto" ? t("shortcutModeAutoHint") : null}
      htmlFor="voice-shortcut-mode"
      control={
        <Select
          value={shortcutMode}
          onValueChange={(mode) =>
            writeVoiceDevicePrefs({ shortcutMode: mode as VoiceShortcutMode })
          }
        >
          <SelectTrigger
            id="voice-shortcut-mode"
            size="sm"
            className="w-52 bg-background"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent align="end">
            {SHORTCUT_MODES.map(({ mode, label }) => (
              <SelectItem key={mode} value={mode}>
                {t(label)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      }
    >
      <Button
        type="button"
        variant="link"
        size="xs"
        className="h-auto self-start p-0"
        onClick={() => navigate("/settings/shortcuts")}
      >
        {t("changeShortcut")}
      </Button>
    </SettingRow>
  )
}
