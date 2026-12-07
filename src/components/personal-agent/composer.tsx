"use client"

/**
 * The personal agent's input box: one line, round at the ends, a "+" on the
 * left (attachments only) on a neutral wash of its own and the send button
 * on the right of the same size, in the theme's colour — solid once there is
 * something to send, a tint of it until then; no shadow, and focus only
 * colours the border.
 * Once the text needs a second line — or a quote or a picture is attached —
 * it opens up: the text takes the box's whole width at the top and the two
 * buttons sit on a row of their own under it, so no line ever runs into
 * them; it stays open until the text is gone (closing at the wrap point
 * would make it flap). It grows with what is typed — the height eases
 * between sizes — up to 40% of the window, then scrolls, the text fading out
 * at the edge it is cut at. Sizes are in rem, so the ends stay round at any
 * app zoom.
 *
 * Everything sent here lands on the timeline at once, unread, and goes out
 * with the next delivery: right away when the agent is idle, after the turn
 * in flight otherwise — so the box sends while the agent works too, and the
 * button stays send. Stopping a turn is on the reply being written (its
 * actions) and in the "⋯" menu, which also stops a compaction.
 *
 * Its own box rather than the board's `TaskMessageComposer`: the `/` menu is
 * the same shared one, listing the skills on disk and inserting the badge that
 * serializes to the skill's `/name` — but not the brain's own session commands,
 * a typed `/compact` among them, which would bypass the compaction codeg keeps
 * account of. No quick messages either, and a quote above the line.
 *
 * What is typed is kept as the assistant's draft, as the conversation box
 * keeps its own: saved a moment after the last edit (and when the box goes,
 * on a switch to another assistant), put back when the box opens again, and
 * dropped once it is sent. Pictures and pasted files are not kept — their
 * bytes live in this box only.
 */

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react"
import { useTranslations } from "next-intl"
import type { JSONContent } from "@tiptap/core"
import { ArrowUp } from "lucide-react"
import { toast } from "sonner"

import {
  ComposerInvocationsPopup,
  useComposerInvocations,
} from "@/components/automations/composer-invocations"
import { ComposerAddMenu } from "@/components/chat/composer/composer-add-menu"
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
import { assistantComposerHandoffId } from "@/components/chat/composer/composer-browser-menu"
import { usePageHandoffAttachment } from "@/components/chat/composer/use-page-handoff-attachment"
import type { InputAttachment } from "@/components/chat/message-input-attachments"
import { useComposerChromeFocus } from "@/components/chat/composer/use-composer-chrome-focus"
import { useComposerMentionLabels } from "@/components/chat/composer/use-composer-mention-labels"
import { useReferenceSearch } from "@/components/chat/composer/use-reference-search"
import { ServerFileBrowserDialog } from "@/components/shared/server-file-browser-dialog"
import { SyncedSpinner } from "@/components/ui/synced-spinner"
import { useReducedMotion } from "@/hooks/use-chat-motion"
import { useShortcutSettings } from "@/hooks/use-shortcut-settings"
import { useBotId } from "@/contexts/personal-agent-context"
import { useOptionalWorkspaceActions } from "@/contexts/workspace-context"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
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
  AvailableCommandInfo,
  PersonalAgentInfo,
  PersonalAgentStatus,
  PromptCapabilitiesInfo,
  PromptInputBlock,
} from "@/lib/types"
import { cn } from "@/lib/utils"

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
const HEIGHT_MS = 180
/** The `/` menu's command list, always empty here: this box offers the skills
 *  on disk and not the brain's own session commands (see the hook call below).
 *  One shared array, so the menu does not re-derive its rows on every render. */
const NO_COMMANDS: AvailableCommandInfo[] = []
/** A fresh browser tab starts here, in the page's own column. */
const NEW_PAGE_URL = "about:blank"
/** How long after the last edit the draft is saved. */
const DRAFT_SAVE_MS = 300

/** The "+": a wash of the text colour — apart from the box's own surface
 *  and from the theme colour the send button carries, translucent so it
 *  reads the same over a workspace background image — a shade deeper on
 *  hover and while its menu is open. */
const PLUS_FILL =
  "bg-foreground/[0.07] hover:bg-foreground/[0.12] aria-expanded:bg-foreground/[0.12] dark:bg-foreground/10 dark:hover:bg-foreground/15 dark:aria-expanded:bg-foreground/15"

/** Where the parts sit: one row, or the text over the buttons. */
const AREAS_LINE = '"plus editor send"'
const AREAS_OPEN =
  '"quote quote quote" "media media media" "editor editor editor" "plus . send"'

/** Whether the editor's text takes more than one line. */
function textWraps(dom: HTMLElement): boolean {
  const first = dom.firstElementChild
  if (!first) return false
  if (dom.childElementCount > 1) return true
  const line = parseFloat(getComputedStyle(dom).lineHeight)
  return (
    Number.isFinite(line) && first.getBoundingClientRect().height > line * 1.4
  )
}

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
  const reduced = useReducedMotion()
  const editorRef = useRef<RichComposerHandle>(null)
  const containerRef = useRef<HTMLDivElement>(null)
  const chromeFocus = useComposerChromeFocus(editorRef)
  const [text, setText] = useState("")
  const [sending, setSending] = useState(false)
  const draftKey = buildPersonalAgentDraftStorageKey(agent)
  // A send from an earlier box for this assistant is still out.
  const [awaiting, setAwaiting] = useState(() => outgoing.has(draftKey))
  const busy = sending || awaiting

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
  // The brain is the agent this box sends to — not the one the assistant's
  // work runs on. An assistant converted before there was a primary to copy a
  // brain from has none: the menu then offers nothing.
  const brainAgentType = agent.agent_type
  // The same extracted menu the task composer uses, so a `/` here behaves as it
  // does in a session: rows from the skills on disk, a pick becomes the badge
  // that serializes to its literal `/name`, and Enter belongs to the menu while
  // it is open.
  //
  // The rows are skills only, and deliberately so. A session's command list
  // comes from its probe of the live agent, and for a Claude- or Kimi-class
  // brain that list is the CLI's own session commands (compact, model, effort,
  // plugin, mcp …) — commands this box does not own, whose `/compact` would
  // send a compaction codeg never accounted for. Skills need no such session:
  // they are read from disk under `/`, which is never what a probe would
  // advertise, so the trigger is forced rather than derived.
  const invocations = useComposerInvocations({
    editorRef,
    agentType: brainAgentType,
    folderPath: agent.workdir,
    availableCommands: NO_COMMANDS,
    diskSkillsTrigger: "/",
  })
  const attach = useComposerAttachments({
    editorRef,
    containerRef,
    // Nothing added while it sends: the box is locked until it returns.
    disabled: status.engine !== "here" || busy,
    promptCapabilities: ASSUMED_PROMPT_CAPABILITIES,
    defaultPath: agent.workdir,
    logLabel: "PersonalAgentComposer",
  })

  // The built-in browser's "send to chat", the same one the conversation's box
  // takes: an element the person picked, a picture of the page, or what it
  // printed lands here, in the box that asked for it. The address is this
  // assistant's, so a page handed to a conversation (or to another assistant's
  // box) is left alone.
  const handoffId = assistantComposerHandoffId(agent)
  // The column beside the chat is the workspace's own file column: a page
  // asked for here is a browser tab of the session. Optional, so the composer
  // still renders where there is no workspace (a preview, a test).
  const workspace = useOptionalWorkspaceActions()
  usePageHandoffAttachment({
    composerId: handoffId,
    attach,
    editorRef,
    embeddedContext: ASSUMED_PROMPT_CAPABILITIES.embedded_context,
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

  const readOnly = status.engine !== "here"
  const botId = useBotId()
  const turn = status.turn
  const empty =
    text.trim().length === 0 &&
    attach.attachments.length === 0 &&
    // eslint-disable-next-line react-hooks/refs -- the pasted files' bytes sit in a ref the editor writes; every edit re-renders, so this reads it fresh
    embeddedBlocks().length === 0
  const canSend = !readOnly && !busy && !empty
  const hasImages = attach.imageAttachments.length > 0
  // The text has needed a second line since the box was last empty.
  const [wrapped, setWrapped] = useState(false)
  // The editor mounts after the first render (`onReady`).
  const [editorReady, setEditorReady] = useState(false)
  const open = wrapped || quoting != null || answering != null || hasImages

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
        setWrapped(false)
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
    if (!busy) return
    const ui = usePersonalAgentUi.getState()
    ui.setComposerSending(bot, true)
    return () => ui.setComposerSending(bot, false)
  }, [bot, busy])
  // The quote as the page has it now: one picked while a send is out is not
  // to be undone by that send's failure.
  const quotingNow = useRef(quoting)
  useEffect(() => {
    quotingNow.current = quoting
  }, [quoting])
  // Back to the line once it is unlocked, when it had the focus.
  const refocus = useRef(false)
  useEffect(() => {
    if (sending || !refocus.current) return
    refocus.current = false
    editorRef.current?.focus()
  }, [sending])

  const send = async () => {
    if (!canSend || !editorRef.current) return
    if (attach.hasUploadingImage || attach.intakePending) {
      toast.message(t("waitForUpload"))
      return
    }
    const body = editorRef.current.getText()
    // The stored draft is what goes: should the box be gone when it lands,
    // that is what the send drops; a box opened again meanwhile restores it,
    // locked until then.
    writeDraft()
    const sentDraft = JSON.stringify(loadMessageInputDraftV2(draftKey))
    const blocks = [...embeddedBlocks(), ...attach.imagePromptBlocks()]
    // What it went with: the box is locked meanwhile, so what is kept for
    // it when it goes is this.
    const sentAttachments = attach.attachments
    // What this send settles, taken now — not read again from the page
    // when it returns.
    const sentAnswer = answering
    const sentQuote = answering ? null : quoting
    const requestId = ++lastRequest
    const ui = usePersonalAgentUi.getState()
    if (sentAnswer) {
      ui.setAnswerSending(bot, { itemId: sentAnswer.itemId, requestId })
    }
    refocus.current =
      containerRef.current?.contains(document.activeElement) ?? false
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
      setWrapped(false)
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

  // Open the box once the text wraps (the editor's own size changes with
  // every wrap, and with the box's width); `onChange` closes it once the
  // text is gone.
  useEffect(() => {
    if (!editorReady) return
    const dom = editorRef.current?.getEditor()?.view.dom
    if (!dom || typeof ResizeObserver === "undefined") return
    // An empty document is one line (its placeholder takes no height), so
    // only real lines open it — blank ones included.
    const ro = new ResizeObserver(() => {
      if (textWraps(dom)) setWrapped(true)
    })
    ro.observe(dom)
    return () => ro.disconnect()
  }, [editorReady])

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

  // The box's height eases to its content's. Measured, not animated with
  // `interpolate-size` / `field-sizing`: WebKit (the macOS and Linux
  // desktops) lacks them. First paint and an unchanged size write nothing.
  const inner = useRef<HTMLDivElement | null>(null)
  const [height, setHeight] = useState<number | null>(null)
  const [eased, setEased] = useState(false)
  useLayoutEffect(() => {
    const el = inner.current
    if (!el || typeof ResizeObserver === "undefined") return
    let first = true
    const ro = new ResizeObserver(() => {
      const next = el.offsetHeight
      setHeight((prev) => (prev === next ? prev : next))
      if (first) {
        first = false
        requestAnimationFrame(() => setEased(true))
      }
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  const placeholder = readOnly
    ? t("readOnly")
    : turn
      ? t("placeholderBusy", { name: agentName })
      : t("placeholder", { name: agentName })

  const buttonBase =
    "inline-flex size-7.5 shrink-0 items-center justify-center rounded-full transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed"

  return (
    <div className="shrink-0 pt-1 pb-4">
      <div className="mx-auto w-full chat-content-w px-4">
        <div
          ref={containerRef}
          {...chromeFocus}
          {...attach.containerDragProps}
          data-open={open || undefined}
          className={cn(
            // Round ends: half the one-line height (1.875rem buttons,
            // 0.5rem padding, a 1px border), in rem so app zoom keeps them
            // round. Border and surface as the conversation's own box: a
            // border that stays visible over a workspace background image,
            // and no fill there (the image shows through, as on the rest of
            // the canvas). No shadow, and no ring on focus: the border takes
            // the ring colour.
            "pa-composer codeg-composer-chrome relative rounded-[calc(1.4375rem+1px)] border border-foreground/15 bg-background ws-transparent-bg transition-colors focus-within:border-ring",
            readOnly && "opacity-60"
          )}
        >
          {/* The `/` menu's panel: portalled by the popup itself, and anchored
              to this box, the same way the task box hangs it off its own. */}
          <ComposerInvocationsPopup inv={invocations} />
          {/* Bottom-anchored: while the height eases, what is cut is the top
              of the text, never the buttons on the bottom row. */}
          <div
            className="flex flex-col justify-end overflow-hidden"
            style={{
              height: height ?? undefined,
              transition:
                eased && !reduced
                  ? `height ${HEIGHT_MS}ms ease-out`
                  : undefined,
            }}
          >
            {/* One grid for both shapes, so the editor never remounts (and
                keeps its text, caret and focus) when the box opens. */}
            <div
              ref={inner}
              // `shrink-0`: at its own height while the box eases around it,
              // or it would measure the easing box and never grow. The
              // buttons sit 0.5rem in from the border all round, and on one
              // line the text starts as far from the "+" (the editor's own
              // start padding: no gap between the columns).
              className="grid shrink-0 grid-cols-[auto_minmax(0,1fr)_auto] items-center p-2"
              style={{ gridTemplateAreas: open ? AREAS_OPEN : AREAS_LINE }}
            >
              <div className="flex" style={{ gridArea: "plus" }}>
                <ComposerAddMenu
                  attachOnly
                  disabled={readOnly || busy}
                  attachments={attach}
                  browserTarget={{ id: handoffId }}
                  // The column beside the chat is the workspace's own: the page
                  // is a browser tab of the session, so it opens there (and is
                  // open in the file column too, signed in as it is).
                  onOpenBrowser={() => {
                    workspace?.openBrowserTab(NEW_PAGE_URL, { activate: true })
                    usePersonalAgentUi.getState().showAux("browser")
                  }}
                  // `border-0`: the button's transparent border would clip
                  // the fill a pixel short of the send button's on each side.
                  triggerClassName={cn(
                    "size-7.5 rounded-full border-0 text-foreground hover:text-foreground [&_svg]:size-4",
                    PLUS_FILL
                  )}
                />
              </div>
              {answering ? (
                <div className="pb-1.5" style={{ gridArea: "quote" }}>
                  <AnswerBar
                    question={answering}
                    onDismiss={() => {
                      onClearAnswer?.()
                      editorRef.current?.focus()
                    }}
                  />
                </div>
              ) : quoting != null ? (
                <div className="pb-1.5" style={{ gridArea: "quote" }}>
                  <QuoteBar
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
                  className="flex gap-2 overflow-x-auto px-1 pb-1.5"
                  style={{ gridArea: "media" }}
                >
                  <ComposerImageThumbnails
                    attachments={attach.imageAttachments}
                    onRemove={attach.removeAttachment}
                    disabled={busy}
                  />
                </div>
              ) : null}
              <div className="min-w-0" style={{ gridArea: "editor" }}>
                <RichComposer
                  ref={editorRef}
                  defaultText=""
                  placeholder={placeholder}
                  ariaLabel={t("ariaLabel")}
                  disabled={readOnly || busy}
                  referenceSearch={referenceSearch}
                  mentionUiLabels={uiLabels}
                  tabLabels={groupLabels}
                  mentionAnchorRef={containerRef}
                  // The `/` menu owns Enter/arrows while it is open, and every
                  // typed or pasted `/name` of one of its rows becomes the same
                  // badge a pick would insert.
                  knownInvocations={invocations.knownInvocations}
                  isExternalMenuOpen={invocations.isOpen}
                  onExternalMenuKeyDown={invocations.onKeyDown}
                  submitShortcut={shortcuts.send_message}
                  newlineShortcut={shortcuts.newline_in_message}
                  onChange={(next) => {
                    setText(next)
                    if (next.length === 0) setWrapped(false)
                    noteDraft()
                    // Read the trigger off the caret: typing `/` or `$` opens
                    // the menu, and a caret that left it closes the menu.
                    invocations.detect()
                  }}
                  onReady={() => setEditorReady(true)}
                  onSubmit={() => void send()}
                  onPasteFiles={attach.handlePasteFiles}
                  onDropFiles={attach.handleEditorDrop}
                  // The text's size and line: `.pa-composer` in globals.css.
                  // No end padding: the strip kept for the scroll bar (10px,
                  // globals.css) is the room before the send button. Half a
                  // pixel more under the text than over it, the 0.5rem the
                  // same: the glyphs sit a little low in their line (the
                  // Chinese ones by up to 0.75px, a lowercase line more), so
                  // on one line the text is centred on the buttons to the eye.
                  className="max-h-[40vh] [&_.codeg-composer-scroll]:ps-2 [&_.codeg-composer-scroll]:pe-0 [&_.codeg-composer-scroll]:pt-[0.21875rem] [&_.codeg-composer-scroll]:pb-[0.28125rem]"
                />
              </div>
              <div className="flex" style={{ gridArea: "send" }}>
                <button
                  type="button"
                  className={cn(
                    buttonBase,
                    canSend
                      ? "bg-primary text-primary-foreground hover:bg-primary/90"
                      : "bg-primary/12 text-primary dark:bg-primary/20"
                  )}
                  disabled={!canSend}
                  onClick={() => void send()}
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
            </div>
          </div>
          {attach.isDragActive ? (
            <div className="pointer-events-none absolute inset-1 z-20 flex items-center justify-center rounded-[1.1875rem] border border-dashed border-primary/50 bg-background/80 text-xs text-muted-foreground">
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
