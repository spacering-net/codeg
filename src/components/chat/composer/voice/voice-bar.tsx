"use client"

import { useEffect, useRef, type ReactNode } from "react"
import { Check, CircleAlert, X } from "lucide-react"
import { useTranslations } from "next-intl"

import { COMPOSER_HOVER_PILL } from "@/components/chat/composer/composer-frame"
import { Button } from "@/components/ui/button"
import { SyncedSpinner } from "@/components/ui/synced-spinner"
import { isDesktop } from "@/lib/transport"
import { cn } from "@/lib/utils"
import { voiceOpenMicSettings } from "@/lib/voice/api"
import type { VoicePartial, VoiceProblem } from "@/lib/voice/types"
import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

import { announce } from "./announce"
import { useVoiceEscape } from "./escape"
import { isFixedInSettings, openVoiceSettings, problemKey } from "./problem"
import { Waveform } from "./waveform"

/** The composer's 2rem buttons; for a finger, 0.25rem more to hit all round
 *  without taking the room. */
const ICON_BUTTON =
  "relative pointer-coarse:after:absolute pointer-coarse:after:-inset-1"

/** `75` → `1:15`. */
function clock(seconds: number): string {
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`
}

/** How long it has been recording. Written straight into the element. */
function Elapsed({ startedAt }: { startedAt: number | null }) {
  const t = useTranslations("Voice.bar")
  const ref = useRef<HTMLSpanElement>(null)
  useEffect(() => {
    const show = () => {
      const el = ref.current
      if (!el) return
      const ms = startedAt === null ? 0 : Date.now() - startedAt
      const time = clock(Math.max(0, Math.floor(ms / 1000)))
      if (el.textContent === time) return
      el.textContent = time
      el.setAttribute("aria-label", t("elapsed", { time }))
    }
    show()
    // Oftener than it changes, or a late tick would skip a second.
    const timer = window.setInterval(show, 250)
    return () => window.clearInterval(timer)
  }, [startedAt, t])
  return (
    <span
      ref={ref}
      role="timer"
      className="shrink-0 text-xs text-muted-foreground tabular-nums"
    />
  )
}

/** The last two lines of what was heard. */
function LiveText({
  partial,
  textInset,
}: {
  partial: VoicePartial
  textInset: string
}) {
  const t = useTranslations("Voice.bar")
  const heard = partial.stable !== "" || partial.tail !== ""
  return (
    <div
      className={cn(
        "flex max-h-10 flex-col justify-end overflow-hidden pe-1 text-sm leading-5",
        textInset
      )}
    >
      <p className="shrink-0 wrap-anywhere whitespace-pre-wrap">
        <span className="sr-only">{t("liveText")} </span>
        {heard ? (
          <>
            {partial.stable}
            <span className="text-muted-foreground">{partial.tail}</span>
          </>
        ) : (
          <span className="text-muted-foreground">{t("listening")}</span>
        )}
      </p>
    </div>
  )
}

function Status({
  className,
  children,
}: {
  className?: string
  children: ReactNode
}) {
  return (
    <div
      className={cn(
        "flex min-w-0 flex-1 items-center gap-2 text-sm text-muted-foreground",
        className
      )}
    >
      {children}
    </div>
  )
}

/**
 * What takes the toolbar's place while dictating: discard, the waveform, the
 * time, done — with the live text above it — then "recognizing", then an
 * error if there is one. Draws nothing when idle.
 */
export function VoiceBar({
  voice,
  className,
  textInset = "ps-1",
}: {
  voice: ComposerVoice
  className?: string
  /** Where a row that starts with words, not a button, starts: the host's own
   *  text's start (a `ps-*` class). */
  textInset?: string
}) {
  const t = useTranslations("Voice")
  const { phase, partial } = voice
  const barRef = useRef<HTMLDivElement>(null)
  const shown = phase !== "idle"

  const discard = () => {
    voice.discard()
    // Polishing: that only skipped it, and the text goes in.
    if (phase !== "polishing") announce(t("announce.discarded"))
  }
  useVoiceEscape(barRef, shown && phase !== "error", discard)

  // An error is an alert and read by itself; that the text is in is said by
  // who put it there (`useComposerVoice`).
  useEffect(() => {
    if (
      phase === "recording" ||
      phase === "transcribing" ||
      phase === "polishing"
    ) {
      announce(t(`announce.${phase}`))
    }
  }, [phase, t])

  // The button that was pressed gives its place to something else, and the
  // focus is lost with it where it was on the button.
  useEffect(() => {
    if (phase === "idle") return
    const { activeElement } = document
    if (activeElement === null || activeElement === document.body) {
      barRef.current?.focus({ preventScroll: true })
    }
  }, [phase])

  if (!shown) return null

  const sendPending = voice.sendPending ? (
    <span className="min-w-0 truncate text-xs text-muted-foreground">
      {t("bar.sendPending")}
    </span>
  ) : null

  return (
    <div
      ref={barRef}
      role="group"
      aria-label={t("bar.label")}
      tabIndex={-1}
      data-voice-phase={phase}
      // The composer takes a tap beside its buttons for one into its text,
      // which on a phone brings up the keyboard.
      onClick={(event) => event.stopPropagation()}
      className={cn(
        "flex w-full min-w-0 cursor-default flex-col gap-1 outline-none",
        className
      )}
    >
      {partial && phase !== "error" ? (
        <LiveText partial={partial} textInset={textInset} />
      ) : null}
      {phase === "error" ? (
        <ErrorRow voice={voice} textInset={textInset} />
      ) : (
        <div className="flex min-h-8 min-w-0 items-center gap-2">
          {phase === "polishing" ? null : (
            <BarButton
              label={t(phase === "transcribing" ? "bar.cancel" : "bar.discard")}
              onClick={discard}
            >
              <X className="size-4" />
            </BarButton>
          )}
          {phase === "recording" ? (
            <>
              <Waveform
                onLevel={voice.onLevel}
                className="h-5 w-0 flex-1 text-primary"
              />
              {sendPending}
              <Elapsed startedAt={voice.startedAt} />
            </>
          ) : (
            // Polishing, no button stands before it.
            <Status className={phase === "polishing" ? textInset : undefined}>
              <SyncedSpinner small className="size-4" />
              <span className="shrink-0">{t(`bar.${phase}`)}</span>
              {sendPending}
            </Status>
          )}
          {phase === "polishing" ? (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              onMouseDown={keepFocus}
              onClick={() => voice.skipPolish()}
            >
              {t("bar.skipPolish")}
            </Button>
          ) : null}
          {phase === "starting" || phase === "recording" ? (
            <BarButton
              label={t("bar.finish")}
              onClick={() => voice.finish()}
              className="bg-primary/12 text-primary hover:bg-primary/20 hover:text-primary dark:bg-primary/20 dark:hover:bg-primary/30"
            >
              <Check className="size-4" />
            </BarButton>
          ) : null}
        </div>
      )}
    </div>
  )
}

/** Leaves the caret, and a phone's keyboard, where they are. */
function keepFocus(event: { preventDefault(): void }): void {
  event.preventDefault()
}

function BarButton({
  label,
  onClick,
  className,
  children,
}: {
  label: string
  onClick: () => void
  className?: string
  children: ReactNode
}) {
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-sm"
      title={label}
      aria-label={label}
      onMouseDown={keepFocus}
      onClick={onClick}
      className={cn(COMPOSER_HOVER_PILL, ICON_BUTTON, className)}
    >
      {children}
    </Button>
  )
}

/** Nothing was recorded, but may be the next time. */
const MAY_PASS: ReadonlySet<VoiceProblem> = new Set<VoiceProblem>([
  "mic_denied",
  "mic_missing",
  "mic_busy",
])

function ErrorRow({
  voice,
  textInset,
}: {
  voice: ComposerVoice
  textInset: string
}) {
  const t = useTranslations("Voice")
  const problem = voice.problem ?? "internal"
  const tryAgain = voice.canRetry
    ? () => voice.retry()
    : MAY_PASS.has(problem)
      ? () => voice.start()
      : null
  return (
    <div className="flex min-h-8 min-w-0 flex-wrap items-center justify-end gap-x-2 gap-y-1">
      <div
        className={cn(
          "flex min-w-[min(12rem,100%)] flex-1 items-start gap-2 text-sm",
          textInset
        )}
      >
        <CircleAlert className="mt-0.5 size-4 shrink-0 text-destructive" />
        <p role="alert" className="min-w-0 wrap-anywhere">
          {t(`errors.${problemKey(problem)}`)}
        </p>
      </div>
      <div className="flex items-center gap-1">
        {problem === "mic_denied" && isDesktop() ? (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              voiceOpenMicSettings().catch((error: unknown) => {
                console.error(
                  "[voice] could not open the microphone settings:",
                  error
                )
              })
            }}
          >
            {t("toasts.openMicSettings")}
          </Button>
        ) : null}
        {isFixedInSettings(problem) ? (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={openVoiceSettings}
          >
            {t("toasts.openSettings")}
          </Button>
        ) : null}
        {tryAgain ? (
          <Button
            type="button"
            variant="secondary"
            size="sm"
            onMouseDown={keepFocus}
            onClick={tryAgain}
          >
            {t("bar.retry")}
          </Button>
        ) : null}
        <BarButton label={t("bar.dismiss")} onClick={() => voice.discard()}>
          <X className="size-4" />
        </BarButton>
      </div>
    </div>
  )
}
