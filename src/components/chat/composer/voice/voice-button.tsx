"use client"

import { Mic } from "lucide-react"
import { useTranslations } from "next-intl"

import { COMPOSER_HOVER_PILL } from "@/components/chat/composer/composer-frame"
import { Button } from "@/components/ui/button"
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useIsMac } from "@/hooks/use-is-mac"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { formatShortcutLabel } from "@/lib/keyboard-shortcuts"
import { cn } from "@/lib/utils"
import { micProblemNow } from "@/lib/voice/capture"
import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

import { problemKey } from "./problem"
import { VoiceSetup } from "./voice-setup"

const stop = (event: { stopPropagation(): void }) => event.stopPropagation()

/**
 * The microphone, left of the send button, with the first-use panel. Draws
 * nothing when voice input is off, and while the bar is up.
 */
export function VoiceButton({
  voice,
  className,
}: {
  voice: ComposerVoice
  className?: string
}) {
  if (!voice.visible || voice.phase !== "idle") return null
  return <Microphone voice={voice} className={className} />
}

function Microphone({
  voice,
  className,
}: {
  voice: ComposerVoice
  className?: string
}) {
  const t = useTranslations("Voice")
  const { shortcuts } = useShortcutSettings()
  const isMac = useIsMac()
  const phone = useMobileUi()

  const problem = micProblemNow()
  const title = problem
    ? t("button.unavailable", { reason: t(`errors.${problemKey(problem)}`) })
    : shortcuts.voice_input && !phone
      ? t("button.startWithShortcut", {
          shortcut: formatShortcutLabel(shortcuts.voice_input, isMac),
        })
      : t("button.start")

  return (
    <Popover
      open={voice.setupOpen}
      onOpenChange={(open) => voice.setSetupOpen(open)}
    >
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          // The panel opens the first time only; otherwise this records.
          aria-haspopup={voice.setupOpen ? "dialog" : undefined}
          disabled={voice.disabled}
          title={title}
          aria-label={title}
          onPointerEnter={() => voice.prewarm()}
          onFocus={() => voice.prewarm()}
          // The caret stays in the editor, and a phone's keyboard as it is.
          onMouseDown={(event) => event.preventDefault()}
          onClick={(event) => {
            // Not the popover's to toggle: `start` decides whether it opens.
            event.preventDefault()
            if (voice.setupOpen) voice.setSetupOpen(false)
            // Where it cannot record it says why (the bar's error).
            else voice.start()
          }}
          className={cn(
            "relative shrink-0 pointer-coarse:after:absolute pointer-coarse:after:-inset-1",
            COMPOSER_HOVER_PILL,
            className
          )}
        >
          <Mic className="size-4" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="end"
        sideOffset={8}
        aria-label={t("setup.title")}
        className="w-80 max-w-[calc(100vw-1rem)]"
        // React hands these on to the composer the button is in, which would
        // take the focus, or open its own context menu.
        onPointerDown={stop}
        onMouseDown={stop}
        onClick={stop}
        onContextMenu={stop}
      >
        <VoiceSetup onClose={() => voice.setSetupOpen(false)} />
      </PopoverContent>
    </Popover>
  )
}
