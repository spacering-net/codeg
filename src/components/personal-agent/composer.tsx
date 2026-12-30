"use client"

/**
 * The personal agent's input box: one line, round at the ends, a "+" on the
 * left (attachments only) on a neutral wash of its own and the send button
 * on the right of the same size, in the theme's colour — solid once there is
 * something to send, a tint of it until then; no shadow, and focus only
 * colours the border.
 * It opens up only for what one line has no room for — the text needing a
 * second line, a quote, a picture: the text takes the box's whole width at
 * the top and the two buttons sit on a row of their own under it, so no line
 * ever runs into them; a wrapped text keeps it open until it fits on the one
 * line again, or is gone (`useTextWrapped`). The focus and a short text leave
 * it one line — the same rule the conversation's box follows. It grows with what is typed —
 * the height eases between sizes — up to 40% of the window, then scrolls, the
 * text fading out at the edge it is cut at. Sizes are in rem, so the ends stay
 * round at any app zoom.
 *
 * Everything sent here lands on the timeline at once, unread, and goes out
 * with the next delivery: right away when the agent is idle, after the turn
 * in flight otherwise — so the box sends while the agent works too, and the
 * button stays send. Stopping a turn is on the reply being written (its
 * actions) and in the "⋯" menu, which also stops a compaction.
 *
 * Its own box rather than the board's `TaskMessageComposer`: no slash
 * commands (a typed `/compact` would bypass the compaction codeg keeps
 * account of), no quick messages or skills, and a quote above the line.
 *
 * What is typed is kept as the assistant's draft, as the conversation box
 * keeps its own: saved a moment after the last edit (and when the box goes,
 * on a switch to another assistant), put back when the box opens again, and
 * dropped once it is sent. Pictures and pasted files are not kept — their
 * bytes live in this box only.
 *
 * It can be dictated to (the microphone, left of send): the box is open
 * meanwhile, the recording's bar in the place of its buttons but send. Sent
 * while dictating, the message goes once its text is in, and the box is
 * locked until then; a text that comes with the box gone goes to the draft.
 */

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
} from "react"
import { useTranslations } from "next-intl"
import type { JSONContent } from "@tiptap/core"
import { ArrowUp } from "lucide-react"
import { toast } from "sonner"

import { SyncedSpinner } from "@/components/ui/synced-spinner"
import { addToDraft } from "@/components/chat/composer/add-to-draft"
import { ComposerAddMenu } from "@/components/chat/composer/composer-add-menu"
import {
  COMPOSER_BLOCK_INSET,
  COMPOSER_CELL_GAP,
  COMPOSER_FRAME_PAD,
  COMPOSER_PILL_ROUND,
  COMPOSER_HOVER_PILL,
  COMPOSER_TEXT_INSET,
  COMPOSER_TEXT_LINE,
  COMPOSER_TEXT_OPEN,
  ComposerFrame,
  composerOpenShape,
  useTextWrapped,
} from "@/components/chat/composer/composer-frame"
import { ComposerImageThumbnails } from "@/components/chat/composer/composer-image-thumbnails"
import {
  RichComposer,
  type RichComposerHandle,
} from "@/components/chat/composer/rich-composer"
import {
  isEmbeddedReferenceUri,
  stripEmbeddedReferences,
} from "@/components/chat/composer/reference-uri"
import { useComposerAttachments } from "@/components/chat/composer/use-composer-attachments"
import type { InputAttachment } from "@/components/chat/message-input-attachments"
import { useComposerChromeFocus } from "@/components/chat/composer/use-composer-chrome-focus"
import { useComposerMentionLabels } from "@/components/chat/composer/use-composer-mention-labels"
import { useReferenceSearch } from "@/components/chat/composer/use-reference-search"
import { VoiceBar, VoiceButton } from "@/components/chat/composer/voice"
import { ServerFileBrowserDialog } from "@/components/shared/server-file-browser-dialog"
import { useOverlayHostHidden } from "@/components/ui/overlay-host-hidden"
import { useWebLinkDown } from "@/hooks/use-web-link"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import {
  useBotId,
  usePersonalAgentSwitch,
} from "@/contexts/personal-agent-context"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import { usePersonalAgentRoster } from "@/stores/personal-agent-roster-store"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"
import { personalAgentSend } from "@/lib/api"
import { extractAppCommandError } from "@/lib/app-error"
import {
  buildPersonalAgentDraftStorageKey,
  clearMessageInputDraftV2,
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "@/lib/message-input-draft"
import type {
  PersonalAgentInfo,
  PersonalAgentStatus,
  PromptCapabilitiesInfo,
  PromptInputBlock,
} from "@/lib/types"
import { cn } from "@/lib/utils"
import { isUnderWay } from "@/lib/voice/session"
import { useVoiceShortcut } from "@/lib/voice/shortcut"
import { useComposerVoice } from "@/lib/voice/use-composer-voice"

import { AnswerBar, type AnsweringQuestion } from "./answer-bar"
import { useMatterError } from "./matter-text"
import { QuoteBar } from "./quote-bar"

/** What the agent is assumed to accept: the engine sends the blocks as
 *  stored, and a pasted image should show as a thumbnail, not a badge. */
const ASSUMED_PROMPT_CAPABILITIES: PromptCapabilitiesInfo = {
  image: true,
  audio: false,
  embedded_context: true,
}
/** How long after the last edit the draft is saved. */
const DRAFT_SAVE_MS = 300

/** Where the parts sit: one row, or the text over the buttons. */
const COLUMNS = "auto minmax(0,1fr) auto auto"
const SHAPE_LINE = { areas: '"plus editor mic send"', columns: COLUMNS }

interface ComposerProps {
  agent: PersonalAgentInfo
  agentName: string
  status: PersonalAgentStatus
  /** The row the next message quotes. */
  quoting: number | null
  /** The assistant's question the next message answers (never with a
   *  quote). */
  answering?: AnsweringQuestion | null
  /** Text to put in the box (a card's message the owner edits first); a
   *  new `n` puts it in again. */
  draft?: { text: string; n: number } | null
  onClearQuote: () => void
  /** A message quoting `rowId` went out: its quote goes, if the page still
   *  has it. */
  onQuoteSent?: (rowId: number) => void
  onClearAnswer?: () => void
  /** A message went out. */
  onSent?: () => void
}

/** Each send's own number, for the window's life: what it settles is its
 *  own, never a later send's. */
let lastRequest = 0

/** The sends out now, by draft key, each with the boxes to tell when it
 *  settles: a box opened again for the assistant meanwhile (the owner
 *  switched away and back) holds the text going out, locked as the box that
 *  sent it was, and lets it go once it went. */
const outgoing = new Map<string, Set<() => void>>()

/** What each assistant's box had attached, by draft key, for the window's
 *  life: the box goes when the owner leaves the page or switches
 *  assistants, and its pictures come back with its text when it opens
 *  again. Kept here rather than with the text draft — pictures are too big
 *  for it, as the conversation box's are never saved either. One still
 *  uploading is not kept: its upload lands in a box that is gone. */
const draftAttachments = new Map<string, InputAttachment[]>()

/** How each draft key's last send ended (`true`: it went): a box opened
 *  again meanwhile lets go of its attachments only if they went — an
 *  image-only send leaves no text draft to tell by. */
const lastSendWent = new Map<string, boolean>()

/** What a send takes from the moment it was asked for. */
interface SendAs {
  answer: AnsweringQuestion | null
  quote: number | null
  /** Back to the line once it went. */
  refocus: boolean
}

/** Whether `kept` is what `sent` held (by each attachment's own id): the
 *  pictures that went, not ones attached since. */
function sameAttachments(
  kept: readonly InputAttachment[] | undefined,
  sent: readonly InputAttachment[]
): boolean {
  if (!kept) return false
  const ids = new Set(sent.map((a) => a.id))
  return kept.every((a) => ids.has(a.id))
}

export function PersonalAgentComposer({
  agent,
  agentName,
  status,
  quoting,
  answering = null,
  draft,
  onClearQuote,
  onQuoteSent,
  onClearAnswer,
  onSent,
}: ComposerProps) {
  const t = useTranslations("PersonalAgent.composer")
  const errorText = useMatterError()
  const tInput = useTranslations("Folder.chat.messageInput")
  const { shortcuts } = useShortcutSettings()
  const editorRef = useRef<RichComposerHandle>(null)
  const containerRef = useRef<HTMLDivElement>(null)
  const chromeFocus = useComposerChromeFocus(editorRef)
  const [text, setText] = useState("")
  const [sending, setSending] = useState(false)
  const draftKey = buildPersonalAgentDraftStorageKey(agent)
  // A send from an earlier box for this assistant is still out.
  const [awaiting, setAwaiting] = useState(() => outgoing.has(draftKey))
  const busy = sending || awaiting
  // Nothing can be sent while the link to the server is down; the draft can
  // still be written.
  const linkDown = useWebLinkDown()
  const readOnly = status.engine !== "here"
  const blocked = readOnly || busy || linkDown

  const { groupLabels, uiLabels, primaryAssistantName } =
    useComposerMentionLabels()
  // The other assistants are named with `@` (D8): the brain reads each as
  // its name and number, and hands work over itself if it should.
  // The workspace's folders, offered whole ahead of the assistant's own
  // files: "@my-app" names the project — not its task worktrees.
  const openFolders = useAppWorkspaceStore((s) => s.folders)
  const mentionFolders = useMemo(
    () =>
      openFolders
        .filter((f) => f.parent_id == null)
        .map((f) => ({ name: f.alias?.trim() || f.name, path: f.path })),
    [openFolders]
  )
  const referenceSearch = useReferenceSearch({
    defaultPath: agent.workdir,
    enabled: true,
    labels: groupLabels,
    excludeAssistantUid: agent.uid,
    primaryAssistantName,
    folders: mentionFolders,
  })

  const tVoice = useTranslations("Voice")
  const phone = useMobileUi()
  // Kept behind another screen (the phone's tabs), or another assistant
  // picked and still being read.
  const hostHidden = useOverlayHostHidden()
  const { switching } = usePersonalAgentSwitch()
  const voice = useComposerVoice({
    editorRef,
    // One box, and one draft, per assistant.
    ownerKey: draftKey,
    saveToDraft: (dictated) => {
      const { entries } = usePersonalAgentRoster.getState()
      // Deleted meanwhile: nobody would see the draft again.
      if (entries && !entries.some((e) => e.id === agent.id)) return false
      addToDraft(draftKey, dictated)
      return true
    },
    hints: [agentName],
    active: !hostHidden && !switching,
    disabled: readOnly || busy,
  })
  useVoiceShortcut(voice, containerRef)
  const voiceUp = voice.phase !== "idle"
  const dictating = isUnderWay(voice.phase)
  // While it sends, and from the press on while the send waits for a
  // dictated text: what goes is what the owner saw.
  const locked = busy || voice.sendPending

  const attach = useComposerAttachments({
    editorRef,
    containerRef,
    // Nothing added while it is locked.
    disabled: readOnly || locked,
    promptCapabilities: ASSUMED_PROMPT_CAPABILITIES,
    defaultPath: agent.workdir,
    logLabel: "PersonalAgentComposer",
  })

  // Its attachments kept as they change — not before the kept ones are back
  // (`attachmentsBack`), which would drop them — and put back once.
  const attachmentsBack = useRef(false)
  useEffect(() => {
    if (!attachmentsBack.current) return
    const kept = attach.attachments.filter(
      (a) => !(a.type === "image" && a.uploading)
    )
    if (kept.length > 0) draftAttachments.set(draftKey, kept)
    else draftAttachments.delete(draftKey)
  }, [attach.attachments, draftKey])
  const { setAttachments } = attach
  useEffect(() => {
    const kept = draftAttachments.get(draftKey)
    if (kept) setAttachments(kept)
    attachmentsBack.current = true
    // Once, for the box's own assistant (the page keys the box by it).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  /** The bytes behind every pasted-file badge still in the document. */
  const embeddedBlocks = useCallback((): PromptInputBlock[] => {
    const editor = editorRef.current?.getEditor()
    if (!editor) return []
    const blocks: PromptInputBlock[] = []
    editor.state.doc.descendants((node) => {
      if (
        node.type.name === "reference" &&
        typeof node.attrs?.uri === "string" &&
        isEmbeddedReferenceUri(node.attrs.uri)
      ) {
        const real = attach.embeddedPayloadsRef.current.get(node.attrs.uri)
        if (real) blocks.push(real)
      }
      return true
    })
    return blocks
  }, [attach.embeddedPayloadsRef])

  const botId = useBotId()
  const turn = status.turn
  const empty =
    text.trim().length === 0 &&
    attach.attachments.length === 0 &&
    // eslint-disable-next-line react-hooks/refs -- the pasted files' bytes sit in a ref the editor writes; every edit re-renders, so this reads it fresh
    embeddedBlocks().length === 0
  // Dictating, the text is still to come.
  const canSend = !blocked && !voice.sendPending && (dictating || !empty)
  const hasImages = attach.imageAttachments.length > 0
  // The editor mounts after the first render (`onReady`).
  const [editorReady, setEditorReady] = useState(false)
  // The focus and the text leave it one line, as the conversation's box: only
  // what one line has no room for opens it.
  const openAnyway =
    quoting != null || answering != null || hasImages || voiceUp
  // The text needs a second line on the one line (until it fits on one again
  // or is gone).
  const wrapped = useTextWrapped(editorRef, editorReady, openAnyway)
  const open = wrapped || openAnyway
  // Only the rows it has: an empty one would still take its gap.
  const quoteRow = answering != null || quoting != null
  const shapeOpen = useMemo(
    () =>
      composerOpenShape(
        COLUMNS,
        [quoteRow && "quote", hasImages && "media", "editor"],
        voiceUp ? "voice voice voice send" : "plus . mic send"
      ),
    [quoteRow, hasImages, voiceUp]
  )

  // The box is one assistant's (the page keys it by them): a send that
  // lands once it is gone — the owner switched assistants meanwhile — leaves
  // the page's quote and scroll, now the next one's, alone.
  const mounted = useRef(false)
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  // The draft: what the last edit left, saved a moment later (`null` clears
  // it; `undefined` is nothing waiting). Taken at the edit, so the box going
  // away before the save — the owner switched assistants — still saves it.
  const pendingDraft = useRef<JSONContent | null | undefined>(undefined)
  const draftTimer = useRef<number | null>(null)
  const writeDraft = useCallback(() => {
    if (draftTimer.current != null) {
      window.clearTimeout(draftTimer.current)
      draftTimer.current = null
    }
    const doc = pendingDraft.current
    if (doc === undefined) return
    pendingDraft.current = undefined
    if (doc) saveMessageInputDraftV2(draftKey, doc)
    else clearMessageInputDraftV2(draftKey)
  }, [draftKey])
  const noteDraft = useCallback(() => {
    const ed = editorRef.current
    if (!ed) return
    // While this assistant's send is out the box is locked, so nothing here
    // is an edit — only the restore or the clear after it. The stored draft
    // has to stay exactly what went: the send compares against it to drop
    // it, and a restore's round-trip (an empty paragraph left by a stripped
    // badge reserializes differently) would keep the sent text alive.
    if (outgoing.has(draftKey)) return
    pendingDraft.current = ed.isEmpty()
      ? null
      : stripEmbeddedReferences(ed.getJSON())
    if (draftTimer.current != null) window.clearTimeout(draftTimer.current)
    draftTimer.current = window.setTimeout(writeDraft, DRAFT_SAVE_MS)
  }, [draftKey, writeDraft])
  useEffect(() => writeDraft, [writeDraft])

  // The saved draft goes back in once the editor is there — before a card's
  // message, which goes after it. Deferred a frame: a restored badge is a
  // React node view, which must not render inside this effect. Read then,
  // not as the box renders: a box this one replaces in the same commit (the
  // page's layout changing) saves what it held only as it goes.
  const [hydrated, setHydrated] = useState(false)
  useEffect(() => {
    if (!editorReady) return
    const raf = requestAnimationFrame(() => {
      const ed = editorRef.current
      const loaded = loadMessageInputDraftV2(draftKey)
      if (ed && loaded) {
        if (loaded.kind === "doc") ed.setDoc(loaded.doc)
        else ed.setText(loaded.markdown)
        setText(ed.getText())
      }
      setHydrated(true)
    })
    return () => cancelAnimationFrame(raf)
    // Once, for the box's own assistant (the page keys the box by it).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editorReady])

  // Opened while an earlier box's send is out: locked until it settles, then
  // emptied if it went (the send drops the stored draft), kept otherwise.
  useEffect(() => {
    if (!awaiting) return
    let live = true
    const settle = () => {
      if (!live) return
      if (!loadMessageInputDraftV2(draftKey)) {
        editorRef.current?.clear()
        pendingDraft.current = null
        writeDraft()
        setText("")
      }
      if (lastSendWent.get(draftKey)) setAttachments([])
      setAwaiting(false)
    }
    const waiting = outgoing.get(draftKey)
    if (waiting) waiting.add(settle)
    // Settled between this box's first render and now.
    else void Promise.resolve().then(settle)
    return () => {
      live = false
      waiting?.delete(settle)
    }
  }, [awaiting, draftKey, writeDraft, setAttachments])

  // While it sends, the box is locked — the text, the attachments, a card's
  // "put in the box" — so what it clears on return is exactly what went:
  // the page reads whether this assistant's box is sending.
  const bot = agent.id
  useEffect(() => {
    if (!locked) return
    const ui = usePersonalAgentUi.getState()
    ui.setComposerSending(bot, true)
    return () => ui.setComposerSending(bot, false)
  }, [bot, locked])
  // The quote as the page has it now: one picked while a send is out is not
  // to be undone by that send's failure.
  const quotingNow = useRef(quoting)
  useEffect(() => {
    quotingNow.current = quoting
  }, [quoting])
  // Back to the line once it is unlocked, when it had the focus.
  const refocus = useRef(false)
  useEffect(() => {
    if (locked || !refocus.current) return
    refocus.current = false
    editorRef.current?.focus()
  }, [locked])

  const submit = async (as: SendAs) => {
    const editor = editorRef.current
    if (blocked || !editor) return
    // Read off the editor: a text dictated just now may not be drawn yet.
    const body = editor.getText()
    const files = embeddedBlocks()
    if (
      body.trim().length === 0 &&
      attach.attachments.length === 0 &&
      files.length === 0
    )
      return
    if (attach.hasUploadingImage || attach.intakePending) {
      toast.message(t("waitForUpload"))
      return
    }
    // The stored draft is what goes: should the box be gone when it lands,
    // that is what the send drops; a box opened again meanwhile restores it,
    // locked until then.
    writeDraft()
    const sentDraft = JSON.stringify(loadMessageInputDraftV2(draftKey))
    const blocks = [...files, ...attach.imagePromptBlocks()]
    // What it went with: the box is locked meanwhile, so what is kept for
    // it when it goes is this.
    const sentAttachments = attach.attachments
    // What this send settles, taken when it was asked for — not read again
    // from the page when it returns.
    const sentAnswer = as.answer
    const sentQuote = as.quote
    const requestId = ++lastRequest
    const ui = usePersonalAgentUi.getState()
    if (sentAnswer) {
      ui.setAnswerSending(bot, { itemId: sentAnswer.itemId, requestId })
    }
    refocus.current = as.refocus
    setSending(true)
    outgoing.set(draftKey, new Set())
    lastSendWent.delete(draftKey)
    let went = false
    try {
      await personalAgentSend(
        body,
        blocks,
        sentQuote,
        botId,
        null,
        sentAnswer?.itemId ?? null
      )
      // The answer's bar goes even when the box is gone meanwhile (the
      // owner switched assistants): it is this assistant's, and answered.
      went = true
      ui.clearAnswerSending(bot, requestId)
      if (sentAnswer) ui.clearPendingAnswer(bot, sentAnswer.itemId)
      if (!mounted.current) {
        // Gone, the box saved what it held — what went (it was locked), and
        // a box opened for the assistant since is locked too. Unless it was
        // written over since (from another window).
        if (JSON.stringify(loadMessageInputDraftV2(draftKey)) === sentDraft) {
          clearMessageInputDraftV2(draftKey)
        }
        if (sameAttachments(draftAttachments.get(draftKey), sentAttachments)) {
          draftAttachments.delete(draftKey)
        }
        return
      }
      editorRef.current?.clear()
      pendingDraft.current = null
      writeDraft()
      attach.clearAttachments()
      setText("")
      if (sentQuote != null) onQuoteSent?.(sentQuote)
      onSent?.()
    } catch (e) {
      ui.clearAnswerSending(bot, requestId)
      // What was typed stays; a question that can no longer be answered
      // takes its bar with it, so the next send is a plain message. One
      // that failed otherwise gets its bar back, should it have gone
      // meanwhile — unless something else was picked since (another
      // question, or a quote, which takes the bar's place), or the box is
      // gone (the owner moved on; what this box saw is not the page's now).
      const key = extractAppCommandError(e)?.i18n_key
      if (sentAnswer) {
        if (
          key === "matterErrors.answerChanged" ||
          key === "matterErrors.answerQueued"
        ) {
          ui.clearPendingAnswer(bot, sentAnswer.itemId)
        } else if (
          mounted.current &&
          !usePersonalAgentUi.getState().pendingAnswer[bot] &&
          quotingNow.current == null
        ) {
          ui.setPendingAnswer({ bot, ...sentAnswer })
        }
      }
      toast.error(errorText(e))
    } finally {
      setSending(false)
      lastSendWent.set(draftKey, went)
      const waiting = outgoing.get(draftKey)
      outgoing.delete(draftKey)
      waiting?.forEach((settle) => settle())
    }
  }

  // A send that waited for a dictated text is the box's as it is by then.
  const latest = useRef({ blocked, submit })
  useLayoutEffect(() => {
    latest.current = { blocked, submit }
  })
  const send = () => {
    if (blocked) return
    const focused = document.activeElement
    // Dictated to on a phone, the keyboard is likely down, and stays so.
    const line =
      dictating && phone
        ? editorRef.current?.getEditor()?.view.dom
        : containerRef.current
    const as: SendAs = {
      answer: answering,
      quote: answering ? null : quoting,
      refocus: line?.contains(focused) ?? false,
    }
    const waits = voice.interceptSend(() => {
      if (latest.current.blocked) toast.warning(tVoice("toasts.notSent"))
      else void latest.current.submit(as)
    })
    // The editor lets go of the focus while it is locked.
    if (waits) refocus.current = as.refocus
    else void submit(as)
  }

  // Quoting focuses the line, ready to type the reply; answering too.
  useEffect(() => {
    if (quoting != null) editorRef.current?.focus()
  }, [quoting])
  const answeringId = answering?.itemId ?? null
  useEffect(() => {
    if (answeringId != null) editorRef.current?.focus()
  }, [answeringId])

  // A card's message to edit first: after what is already typed, never in
  // place of it.
  const draftN = draft?.n
  // One the box was opened with is not new: a draft goes in once.
  const draftApplied = useRef(draftN ?? null)
  useEffect(() => {
    const editor = editorRef.current
    if (!hydrated || draftN == null || !draft || !editor) return
    if (draftApplied.current === draftN) return
    draftApplied.current = draftN
    const before = editor.isEmpty() ? "" : editor.getText().trimEnd()
    const next = before ? `${before}\n\n${draft.text}` : draft.text
    editor.setText(next)
    setText(next)
    editor.focus()
    // Only a new draft puts it in.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draftN, hydrated])

  // Text scrolled past the editor's top or bottom edge fades out there.
  // Wired once the editor is there: TipTap remounts its scroller when the
  // editor arrives, so the one present at first render goes away.
  useEffect(() => {
    if (!editorReady) return
    const scroller = containerRef.current?.querySelector<HTMLElement>(
      ".codeg-composer-scroll"
    )
    if (!scroller || typeof ResizeObserver === "undefined") return
    const update = () => {
      // Only padding scrolled away cuts no text: no fade for that (nor for
      // the line being typed at the bottom, which the editor keeps in view).
      const style = getComputedStyle(scroller)
      const padTop = parseFloat(style.paddingTop) || 0
      const padBottom = parseFloat(style.paddingBottom) || 0
      const top = scroller.scrollTop > padTop + 1
      const bottom =
        scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop >
        padBottom + 1
      const fade = [top ? "top" : "", bottom ? "bottom" : ""]
        .filter(Boolean)
        .join(" ")
      if (fade) scroller.setAttribute("data-fade", fade)
      else scroller.removeAttribute("data-fade")
    }
    const ro = new ResizeObserver(update)
    ro.observe(scroller)
    let content: Element | null = null
    const watchContent = () => {
      const next = scroller.firstElementChild
      if (next && next !== content) {
        if (content) ro.unobserve(content)
        content = next
        ro.observe(next)
      }
    }
    const mo = new MutationObserver(watchContent)
    mo.observe(scroller, { childList: true })
    watchContent()
    update()
    scroller.addEventListener("scroll", update, { passive: true })
    return () => {
      ro.disconnect()
      mo.disconnect()
      scroller.removeEventListener("scroll", update)
    }
  }, [editorReady])

  const placeholder = readOnly
    ? t("readOnly")
    : linkDown
      ? tInput("writeWhileOffline")
      : turn
        ? t("placeholderBusy", { name: agentName })
        : t("placeholder", { name: agentName })

  const buttonBase =
    "inline-flex size-8 shrink-0 items-center justify-center rounded-4xl transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed"

  return (
    <div data-bottom-dock="" className="shrink-0 pt-1 pb-4">
      <div
        className="relative mx-auto w-full chat-content-w px-4"
        data-decor-part="composer-box"
        style={{ "--decor-box-inset": "1rem" } as CSSProperties}
      >
        <div
          ref={containerRef}
          {...chromeFocus}
          {...attach.containerDragProps}
          data-open={open || undefined}
          className={cn(
            // The conversation's box's measure (`ComposerFrame`): round
            // ends, in rem so app zoom keeps them round. A border that stays
            // visible over a workspace background image, and no fill there
            // (the image shows through, as on the rest of the canvas). No
            // shadow, and no ring on focus: the border takes the ring colour.
            "pa-composer codeg-composer-pill codeg-composer-chrome relative border border-foreground/15 bg-background ws-transparent-bg transition-colors focus-within:border-ring",
            COMPOSER_PILL_ROUND,
            readOnly && "opacity-60"
          )}
        >
          {/* 0.5rem in from the border and between the parts, the text
              included (see `COMPOSER_FRAME_PAD`). */}
          <ComposerFrame
            open={open}
            line={SHAPE_LINE}
            expanded={shapeOpen}
            className={COMPOSER_FRAME_PAD}
          >
            {voiceUp ? null : (
              <div className="flex" style={{ gridArea: "plus" }}>
                <ComposerAddMenu
                  attachOnly
                  disabled={readOnly || locked}
                  attachments={attach}
                  // The glyph at the send button's arrow's size: the two are
                  // drawn on the same 16px, 14px-wide grid.
                  triggerClassName={cn(
                    "size-8 [&_svg]:size-4",
                    COMPOSER_HOVER_PILL
                  )}
                />
              </div>
            )}
            {answering ? (
              <div style={{ gridArea: "quote" }}>
                <AnswerBar
                  className={COMPOSER_BLOCK_INSET}
                  question={answering}
                  onDismiss={() => {
                    onClearAnswer?.()
                    editorRef.current?.focus()
                  }}
                />
              </div>
            ) : quoting != null ? (
              <div style={{ gridArea: "quote" }}>
                <QuoteBar
                  className={COMPOSER_BLOCK_INSET}
                  targetId={quoting}
                  onDismiss={() => {
                    onClearQuote()
                    // Back to the line, to go on typing.
                    editorRef.current?.focus()
                  }}
                />
              </div>
            ) : null}
            {hasImages ? (
              <div
                className={cn(
                  "flex gap-2 overflow-x-auto",
                  COMPOSER_BLOCK_INSET
                )}
                style={{ gridArea: "media" }}
              >
                <ComposerImageThumbnails
                  attachments={attach.imageAttachments}
                  onRemove={attach.removeAttachment}
                  disabled={locked}
                />
              </div>
            ) : null}
            <div
              className={cn("min-w-0", !open && COMPOSER_CELL_GAP)}
              style={{ gridArea: "editor" }}
            >
              <RichComposer
                ref={editorRef}
                defaultText=""
                placeholder={placeholder}
                ariaLabel={t("ariaLabel")}
                disabled={readOnly || locked}
                referenceSearch={referenceSearch}
                mentionUiLabels={uiLabels}
                tabLabels={groupLabels}
                mentionAnchorRef={containerRef}
                submitShortcut={shortcuts.send_message}
                newlineShortcut={shortcuts.newline_in_message}
                onChange={(next) => {
                  setText(next)
                  noteDraft()
                }}
                onReady={() => setEditorReady(true)}
                onSubmit={send}
                // A phone has no pointer coming near the microphone first.
                onFocus={phone ? voice.prewarm : undefined}
                onPasteFiles={attach.handlePasteFiles}
                onDropFiles={attach.handleEditorDrop}
                // The text's line: `.codeg-composer-pill` in globals.css; its
                // padding by the shape (see `ComposerFrame`'s measure).
                className={cn(
                  "max-h-[40vh]",
                  open ? COMPOSER_TEXT_OPEN : COMPOSER_TEXT_LINE
                )}
              />
            </div>
            {voiceUp ? (
              <div className="min-w-0" style={{ gridArea: "voice" }}>
                <VoiceBar voice={voice} textInset={COMPOSER_TEXT_INSET} />
              </div>
            ) : voice.visible ? (
              <div
                className={cn("flex", COMPOSER_CELL_GAP)}
                style={{ gridArea: "mic" }}
              >
                <VoiceButton voice={voice} />
              </div>
            ) : null}
            <div
              className={cn(
                "flex",
                COMPOSER_CELL_GAP,
                // Beside the bar's buttons, under its live text.
                voiceUp && "self-end"
              )}
              style={{ gridArea: "send" }}
            >
              <button
                type="button"
                className={cn(
                  buttonBase,
                  canSend
                    ? "bg-primary text-primary-foreground hover:bg-primary/90"
                    : "bg-primary/12 text-primary dark:bg-primary/20"
                )}
                disabled={!canSend}
                // The caret stays in the text, as with the bar's buttons.
                onMouseDown={
                  dictating ? (event) => event.preventDefault() : undefined
                }
                onClick={send}
                title={turn ? t("queue") : t("send")}
                aria-label={turn ? t("queue") : t("send")}
              >
                {busy ? (
                  <SyncedSpinner small className="size-4" />
                ) : (
                  <ArrowUp className="size-4" />
                )}
              </button>
            </div>
          </ComposerFrame>
          {attach.isDragActive ? (
            <div className="pointer-events-none absolute inset-1 z-20 flex items-center justify-center rounded-[calc(var(--radius)*2)] border border-dashed border-primary/50 bg-background/80 text-xs text-muted-foreground">
              {tInput("dropFilesToAttach")}
            </div>
          ) : null}
          {!attach.showNativePaperclip && (
            <ServerFileBrowserDialog
              open={attach.serverFilePickerOpen}
              onOpenChange={attach.setServerFilePickerOpen}
              onSelect={attach.handleServerFilesSelected}
              initialPath={agent.workdir}
            />
          )}
        </div>
      </div>
    </div>
  )
}
