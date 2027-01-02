import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type RefObject,
} from "react"
import { useLocale, useTranslations } from "next-intl"
import { toast } from "sonner"

import type { RichComposerHandle } from "@/components/chat/composer/rich-composer"
import { announce } from "@/components/chat/composer/voice/announce"
import { openSettingsWindow } from "@/lib/api"
import { copyTextToClipboard } from "@/lib/utils"

import { voicePrepare } from "./api"
import { micProblemNow, type Unsubscribe } from "./capture"
import {
  DictationSlot,
  type DictationNotice,
  type RetryOrDiscard,
} from "./controller"
import { readVoiceDevicePrefs } from "./device-prefs"
import { IDLE_SESSION, isUnderWay, type VoicePhase } from "./session"
import { useVoiceSettings, useVoiceStore } from "./store"
import type { VoicePartial, VoiceProblem } from "./types"

export interface ComposerVoiceOptions {
  editorRef: RefObject<RichComposerHandle | null>
  /**
   * Which composer content this is (a conversation, a draft tab, a task). A
   * change while dictating is the person leaving: the recording ends and its
   * text goes to the composer it was meant for.
   */
  ownerKey: string
  /**
   * Adds the text to this owner's draft once its composer is no longer here;
   * `false`: there is no such draft any more. The function of the render the
   * recording began in is the one called. Without it, or on `false`, the
   * text is offered to copy.
   */
  saveToDraft?: (text: string) => boolean
  /** More words for the recognizer, e.g. the project's name. */
  hints?: string[]
  /** The project folder it is in: what that allows counts for the polishing
   *  agent too. */
  folderPath?: string | null
  /**
   * `false`: the composer is still mounted but not the one being looked at (a
   * tab in the background). Nothing can be started then. Becoming so ends a
   * recording: its text still goes into this editor, but a send that waited
   * for it is dropped. Default `true`.
   */
  active?: boolean
  /** The composer takes no input now; nothing can be started. */
  disabled?: boolean
}

/** A composer's dictation, for its button, its bar and its send. */
export interface ComposerVoice {
  /** Show the microphone at all (not when voice input is off). */
  visible: boolean
  disabled: boolean
  phase: VoicePhase
  /** A send waits for the text: keep the editor read-only. */
  sendPending: boolean
  /** What was heard so far, while recording with a live engine. */
  partial: VoicePartial | null
  /** With `phase: "error"`. */
  problem: VoiceProblem | null
  /** The audio is still there and `retry` recognizes it again. */
  canRetry: boolean
  /** `Date.now()` of the first audio. */
  startedAt: number | null
  /** The first-use panel (`VoiceButton` shows it). `start` opens it instead
   *  of recording when no engine was chosen or it is not ready. */
  setupOpen: boolean
  setSetupOpen(open: boolean): void
  /** Load the engine: the pointer or focus came near. Cheap to repeat. */
  prewarm(): void
  start(): void
  /** Ends the recording and inserts the text. */
  finish(): void
  /** `start` when idle, `finish` while recording. */
  toggle(): void
  /** Recording or recognizing: throws it away. Polishing: `skipPolish`.
   *  Error: closes it. */
  discard(): void
  /** Inserts the text as it was recognized. */
  skipPolish(): void
  retry(): void
  onLevel(cb: (level: number) => void): Unsubscribe
  /**
   * For the composer's send. While a dictation is under way it takes the
   * send over and returns `true`: the recording ends, and `send` runs once
   * the text is in — if everything went well and the person is still here.
   * Otherwise `false`: send now.
   */
  interceptSend(send: () => void): boolean
  /** Something other than the dictation changes what a waiting send would
   *  send, or where: it does not go, and the text is only inserted. */
  dropSend(): void
}

type Translate = ReturnType<typeof useTranslations<"Voice">>

// ── the button before the settings are read ─────────────────────────────────

// Until the settings are here the button shows, as it does for everybody who
// did not turn voice input off. Those who did are remembered on this device,
// so that it does not flash up for them on every page load.
const OFF_KEY = "settings:voice-off:v1"

function wasOff(): boolean {
  try {
    return window.localStorage.getItem(OFF_KEY) !== null
  } catch {
    return false
  }
}

function rememberOff(off: boolean): void {
  try {
    if (off) window.localStorage.setItem(OFF_KEY, "1")
    else window.localStorage.removeItem(OFF_KEY)
  } catch {
    // Not remembered, then.
  }
}

const subscribeNever = () => () => {}

// ── loading the engine ahead ────────────────────────────────────────────────

const PREWARM_EVERY_MS = 10_000
let prewarmedAt = -Infinity

function prewarm(): void {
  const { settings, status } = useVoiceStore.getState()
  if (settings?.engine !== "local" || !status?.ready) return
  const now = Date.now()
  if (now - prewarmedAt < PREWARM_EVERY_MS) return
  prewarmedAt = now
  // What is wrong is told when a recording is started.
  void voicePrepare().catch(() => {})
}

// ── where a text goes ───────────────────────────────────────────────────────

interface MountedComposer {
  ownerKey: string
  editorRef: RefObject<RichComposerHandle | null>
  /** It takes input, nothing is being composed in it, and it has no dictation
   *  of its own under way. */
  isFree(): boolean
}

/** The composers on screen: a text whose composer went away may find its
 *  owner opened again. */
const composers = new Set<MountedComposer>()

async function insertAt(
  anchor: ReturnType<RichComposerHandle["beginDictation"]>,
  text: string
): Promise<boolean> {
  if (!anchor) return false
  try {
    return await anchor.insert(text)
  } catch (error) {
    // The words are not lost over it; they are offered another way.
    console.error("[voice] could not insert the text:", error)
    return false
  } finally {
    anchor.release()
  }
}

/** Into the owner's composer if it is there, else its draft, else offered to
 *  copy: also when the owner keeps no draft, since a composer opened for it
 *  again is a new one. `true`: into a composer. */
async function deliverElsewhere(
  text: string,
  ownerKey: string,
  saveToDraft: ((text: string) => boolean) | undefined,
  t: Translate
): Promise<boolean> {
  const composer = [...composers].find((c) => c.ownerKey === ownerKey)
  if (composer?.isFree() && saveToDraft) {
    const anchor = composer.editorRef.current?.beginDictation(true) ?? null
    if (await insertAt(anchor, text)) {
      announce(t("announce.inserted"))
      return true
    }
  }
  // An open composer would write its own content over the draft.
  const open = [...composers].some((c) => c.ownerKey === ownerKey)
  if (!open && saveToDraft?.(text)) {
    toast(t("toasts.savedToDraft"))
    announce(t("announce.inserted"))
  } else {
    offerToCopy(text, t)
  }
  return false
}

function offerToCopy(text: string, t: Translate): void {
  const id = toast(t("toasts.composerGone"), {
    description: text,
    duration: Infinity,
    closeButton: true,
    action: {
      label: t("toasts.copy"),
      onClick: (event) => {
        // It stays until the text is really copied.
        event.preventDefault()
        void copyTextToClipboard(text).then((copied) => {
          if (!copied) return
          toast.dismiss(id)
          toast.success(t("toasts.copied"))
        })
      },
    },
  })
}

// ── what is told in passing ─────────────────────────────────────────────────

/** The missing microphone already told about: once is enough. */
let toldMissing: string | null = null

function tell(notice: DictationNotice, t: Translate): void {
  const settings = {
    label: t("toasts.openSettings"),
    onClick: () => {
      void openSettingsWindow("voice").catch((error: unknown) => {
        console.warn("[voice] could not open the settings:", error)
      })
    },
  }
  switch (notice.kind) {
    case "micFellBack": {
      const name = readVoiceDevicePrefs().mic?.label ?? ""
      if (toldMissing === name) return
      toldMissing = name
      toast(t("toasts.micFellBack", { name, current: notice.label }))
      return
    }
    case "silent":
      toast(t("toasts.silent"), { action: settings })
      return
    case "limit":
      toast(
        t(
          notice.limit === "silence"
            ? "toasts.silenceStopped"
            : "toasts.maxLength"
        )
      )
      return
    case "interrupted":
      toast.warning(t("toasts.interrupted"))
      return
    case "cutShort":
      toast.warning(t("toasts.cutShort"))
      return
    case "notSent":
      toast.warning(t("toasts.notSent"))
      return
    case "polishFailed":
      toast.warning(
        t(notice.timedOut ? "toasts.polishTimedOut" : "toasts.polishFailed"),
        { action: settings }
      )
  }
}

function tellFailedAway(
  problem: VoiceProblem,
  again: RetryOrDiscard | null,
  t: Translate
): void {
  const message = t(`errors.${problem}`)
  if (!again) {
    toast.error(message)
    return
  }
  toast.error(message, {
    duration: Infinity,
    closeButton: true,
    onDismiss: again.discard,
    action: { label: t("bar.retry"), onClick: again.retry },
  })
}

// ── the hook ────────────────────────────────────────────────────────────────

export function useComposerVoice(options: ComposerVoiceOptions): ComposerVoice {
  const { editorRef, ownerKey, active = true, disabled = false } = options
  const t = useTranslations("Voice")
  const uiLocale = useLocale()
  const settings = useVoiceSettings()
  const rememberedOff = useSyncExternalStore(
    subscribeNever,
    wasOff,
    () => false
  )
  const off = settings ? !settings.enabled : rememberedOff
  const [setupOpen, setSetupOpen] = useState(false)
  const [slot] = useState(() => new DictationSlot())
  const state = useSyncExternalStore(
    slot.subscribe,
    slot.getState,
    () => IDLE_SESSION
  )

  const latest = useRef({ options, t, uiLocale })
  useLayoutEffect(() => {
    latest.current = { options, t, uiLocale }
  })

  useEffect(() => {
    if (settings) rememberOff(!settings.enabled)
  }, [settings])

  // A layout effect, because its cleanup still finds the editor with what
  // was in it: the text around the place is taken along.
  useLayoutEffect(() => {
    const composer = {
      ownerKey,
      editorRef,
      isFree: () =>
        !latest.current.options.disabled &&
        !editorRef.current?.getEditor()?.view.composing &&
        !isUnderWay(slot.getState().phase),
    }
    composers.add(composer)
    return () => {
      composers.delete(composer)
      slot.leave()
    }
  }, [ownerKey, editorRef, slot])

  useLayoutEffect(() => {
    if (!active) slot.stepAside()
  }, [active, slot])

  const start = useCallback(() => {
    const { options: now, t: tNow, uiLocale: locale } = latest.current
    if (now.disabled || now.active === false || !slot.canStart()) return
    const { settings: chosen, status } = useVoiceStore.getState()
    if (chosen && !chosen.enabled) return
    // A microphone that cannot work is told first: no engine helps then. With
    // the settings not read yet it records, and the backend says what is
    // missing.
    const ready = !chosen || !status || (chosen.engine !== null && status.ready)
    if (!ready && micProblemNow() === null) {
      setSetupOpen(true)
      return
    }
    setSetupOpen(false)
    const { ownerKey: owner, saveToDraft, hints = [], folderPath = null } = now
    const anchor = now.editorRef.current?.beginDictation() ?? null
    slot.start({
      uiLocale: locale,
      hints,
      folderPath,
      context: () => anchor?.context() ?? { before: "", after: "" },
      deliver: async (text, left) => {
        if (!left && (await insertAt(anchor, text))) {
          announce(tNow("announce.inserted"))
          return true
        }
        return deliverElsewhere(text, owner, saveToDraft, tNow)
      },
      notice: (notice) => tell(notice, tNow),
      failedAway: (problem, again) => tellFailedAway(problem, again, tNow),
      needsSetup: () => setSetupOpen(true),
      release: () => anchor?.release(),
    })
  }, [slot])

  const { phase } = state
  const toggle = useCallback(() => {
    const { phase: now } = slot.getState()
    if (now === "starting" || now === "recording") slot.finish()
    else start()
  }, [slot, start])
  const interceptSend = useCallback(
    (send: () => void) => slot.sendWhenDone(send),
    [slot]
  )

  return useMemo(
    () => ({
      visible: !off,
      disabled,
      phase,
      sendPending: state.sendPending,
      partial: state.partial,
      problem: state.problem,
      canRetry: state.canRetry,
      startedAt: state.startedAt,
      setupOpen,
      setSetupOpen,
      prewarm,
      start,
      finish: slot.finish,
      toggle,
      discard: slot.discard,
      skipPolish: slot.skipPolish,
      retry: slot.retry,
      onLevel: slot.onLevel,
      interceptSend,
      dropSend: slot.dropSend,
    }),
    [off, disabled, phase, state, setupOpen, start, toggle, interceptSend, slot]
  )
}
