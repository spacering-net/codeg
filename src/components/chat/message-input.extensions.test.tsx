/**
 * The composer side of prompt admission (plan §7.3, deltas D51).
 *
 * A prompt an extension admitted but a running turn kept from being consumed
 * comes back held: the queue takes its one-time handle and the approved
 * display copy, and the flush sends the handle (`promptHandle`) instead of the
 * draft, so the hooks never run twice. A prompt an extension refused changed
 * nothing: the text stays with the user, with the reason. And extensions can
 * fill — never send — a conversation's draft.
 *
 * The backend is F0's mock transport behind the real `api.ts`.
 */

import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { toast } from "sonner"
import type { ComponentProps } from "react"
import type { Editor } from "@tiptap/core"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import type { RichComposerHandle } from "./composer/rich-composer"
import { serializeDocToText } from "./composer/to-prompt-blocks"

// MessageInput keeps its RichComposer handle to itself: capture it through a
// partial mock that still renders the real composer (as message-input.test).
const composerHandle = vi.hoisted(() => ({
  current: null as RichComposerHandle | null,
}))
vi.mock("./composer/rich-composer", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("./composer/rich-composer")>()
  const React = await import("react")
  const Captured = React.forwardRef<
    RichComposerHandle,
    ComponentProps<typeof actual.RichComposer>
  >((props, ref) => {
    const assign = (handle: RichComposerHandle | null) => {
      composerHandle.current = handle
      if (typeof ref === "function") ref(handle)
      else if (ref) ref.current = handle
    }
    return React.createElement(actual.RichComposer, { ...props, ref: assign })
  })
  Captured.displayName = "CapturedRichComposer"
  return { ...actual, RichComposer: Captured }
})

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
vi.mock("@/hooks/use-shortcut-settings", () => ({
  useShortcutSettings: () => ({
    shortcuts: {
      send_message: "enter",
      newline_in_message: "shift+enter",
      voice_input: "mod+shift+d",
    },
  }),
}))
// Dictating itself is `message-input.voice.test.tsx`'s. Here voice input is
// off.
vi.mock("@/lib/voice/use-composer-voice", async () => {
  const { fakeVoice } = await import("./composer/voice/fake-voice")
  const off = fakeVoice({ visible: false })
  return { useComposerVoice: () => off }
})
vi.mock("@/hooks/use-agent-skills", () => ({ useAgentSkills: () => [] }))
vi.mock("@/hooks/use-built-in-experts", () => ({ useBuiltInExperts: () => [] }))
vi.mock("@/hooks/use-built-in-science", () => ({ useBuiltInScience: () => [] }))
vi.mock("@/hooks/use-enabled-skill-ids", () => ({
  useEnabledSkillIds: () => ({
    enabledIds: new Set(),
    providers: new Map(),
    providersKnown: true,
    ready: false,
    supported: true,
  }),
}))
vi.mock("@/components/chat/composer/use-reference-search", () => ({
  useReferenceSearch: () => async () => [],
}))
vi.mock("@/components/chat/conversation-context-bar", () => ({
  ConversationContextBar: ({
    extraContent,
  }: {
    extraContent?: React.ReactNode
  }) => <div data-testid="ctx-bar">{extraContent}</div>,
  ConversationFolderBranchPicker: () => null,
  useConversationFolderBranchPickerVisible: () => false,
}))
vi.mock("./composer-context-usage", () => ({
  ComposerContextUsage: () => null,
}))
vi.mock("./composer-connection-status", () => ({
  ComposerConnectionStatus: () => null,
}))
vi.mock("@/lib/platform", () => ({
  isDesktop: () => false,
  openFileDialog: vi.fn(),
  openUrl: vi.fn(async () => {}),
}))
vi.mock("@/hooks/use-open-file-target", () => ({
  useOpenFileTarget: () => async () => {},
}))
vi.mock("@/lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/api")>()),
  quickMessagesList: vi.fn(async () => []),
  uploadAttachment: vi.fn(() => new Promise(() => {})),
}))
vi.mock("sonner", () => ({
  toast: {
    error: vi.fn(),
    info: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    dismiss: vi.fn(),
  },
}))
vi.mock("@/hooks/use-appearance", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/hooks/use-appearance")>()),
  useZoomLevel: () => ({ zoomLevel: 100, setZoomLevel: () => {} }),
}))

import enMessages from "@/i18n/messages/en.json"
import b1Messages from "@/i18n/extensions/B1.json"
import x3Messages from "@/i18n/extensions/X3.json"
import { useMessageQueue } from "@/hooks/use-message-queue"
import { acpPrompt, acpPromptOutcome, submitSessionFeedback } from "@/lib/api"
import {
  draftFromDisplayCopy,
  heldPromptOf,
  promptSendArgs,
} from "@/lib/extensions/acp-compat"
import {
  __resetComposerDraftForTests,
  requestComposerDraft,
} from "@/lib/extensions/composer-draft"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type { ExtensionContributions } from "@/lib/extensions/types.gen"
import { TurnBusyError } from "@/lib/turn-busy"
import type { PromptCapabilitiesInfo, PromptInputBlock } from "@/lib/types"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { MessageInput } from "./message-input"

const CAPS: PromptCapabilitiesInfo = {
  image: true,
  audio: false,
  embedded_context: true,
}

// The X3 fragment as the checkpoint merges it (`extensions.X3`).
const messages = {
  ...enMessages,
  extensions: {
    ...((enMessages as { extensions?: Record<string, unknown> }).extensions ??
      {}),
    X3: x3Messages.en,
    B1: b1Messages.en,
  },
}
const MI = enMessages.Folder.chat.messageInput
const X3 = x3Messages.en

const display = {
  text: "go left (keep PROJ-142 in scope)",
  blocks: [{ type: "text" as const, text: "go left (keep PROJ-142 in scope)" }],
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport({ mode: "web" })
})

afterEach(() => {
  cleanup()
  composerHandle.current = null
  __resetComposerDraftForTests()
  resetExtensionsStore()
  vi.clearAllMocks()
})

function tree(props: Partial<ComponentProps<typeof MessageInput>>) {
  return (
    <NextIntlClientProvider locale="en" messages={messages}>
      <MessageInput onSend={vi.fn()} promptCapabilities={CAPS} {...props} />
    </NextIntlClientProvider>
  )
}

async function mount(props: Partial<ComponentProps<typeof MessageInput>>) {
  const view = render(tree(props))
  await waitFor(
    () => expect(composerHandle.current?.getEditor()).toBeTruthy(),
    { timeout: 5000 }
  )
  const editor = composerHandle.current?.getEditor()
  if (!editor) throw new Error("composer editor not mounted")
  return { view, editor }
}

/** Mid-turn, with the queue/steer split (as message-input.test). */
function prompting(
  props: Partial<ComponentProps<typeof MessageInput>>
): Partial<ComponentProps<typeof MessageInput>> {
  return {
    isPrompting: true,
    disabled: true,
    onCancel: vi.fn(),
    onEnqueue: vi.fn(),
    steerChannel: "native",
    ...props,
  }
}

function typeDraft(editor: Editor, text: string) {
  act(() => {
    editor.commands.insertContent(text)
  })
}

async function clickSteer() {
  const user = userEvent.setup()
  await waitFor(() =>
    expect(screen.getByLabelText(MI.steerIntoTurn)).toBeInTheDocument()
  )
  await user.click(screen.getByLabelText(MI.steerIntoTurn))
  await user.click(
    await screen.findByRole("menuitem", { name: MI.steerIntoTurn })
  )
}

/** `onSteer` as the conversation view wires it: the real feedback call. */
function steerThroughBackend() {
  return vi.fn(async (text: string, blocks?: PromptInputBlock[]) => {
    await submitSessionFeedback("c-1", text, blocks)
  })
}

function pressEnter(editor: Editor) {
  act(() => {
    ;(editor.view.dom as HTMLElement).dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        bubbles: true,
        cancelable: true,
      })
    )
  })
}

describe("MessageInput", () => {
  it("offers stop while a sent prompt is being admitted", async () => {
    // E2Efix7 (E2E-R-mac O5): a slow `prompt.before` keeps the turn from
    // starting; the prompt is already on screen, so the composer offers the
    // stop that takes it back (`acp_cancel` answers it `cancelled`).
    const onCancel = vi.fn()
    await mount({ isAdmitting: true, onCancel })
    expect(screen.queryByTitle(MI.send)).toBeNull()
    fireEvent.click(screen.getByRole("button", { name: MI.cancel }))
    expect(onCancel).toHaveBeenCalledTimes(1)

    // Admitted (the turn runs) or answered: send again.
    cleanup()
    await mount({ isAdmitting: false, onCancel })
    expect(screen.getByTitle(MI.send)).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: MI.cancel })).toBeNull()
  })

  it("queues the handle and display copy of a rerouted prompt", async () => {
    // Admitted by an extension, then a turn got in first: the send is
    // rejected as busy, holding the prompt the backend keeps.
    const held = { kind: "rerouted", handle: "ph-1", display }
    backend.answer("acp_send_prompt", held)
    const error = await acpPrompt(
      "c-1",
      [{ type: "text", text: "go left" }],
      3,
      12,
      "optimistic-1"
    ).catch((e: unknown) => e)
    expect(error).toBeInstanceOf(TurnBusyError)
    const prompt = heldPromptOf(error)
    expect(prompt).toEqual({ handle: "ph-1", display })
    if (!prompt) return

    // The conversation view queues it (`onRerouted`): the row shows the
    // approved copy and carries the handle, not the draft.
    const { result } = renderHook(() => useMessageQueue(12))
    act(() =>
      result.current.enqueue(draftFromDisplayCopy(prompt.display), "code", {
        promptHandle: prompt.handle,
      })
    )
    expect(result.current.queue).toHaveLength(1)
    expect(result.current.queue[0]).toMatchObject({
      draft: { displayText: display.text, blocks: display.blocks },
      modeId: "code",
      promptHandle: "ph-1",
    })

    // A busy bounce of that row keeps its handle; an edit is new content.
    const row = result.current.queue[0]
    act(() => {
      result.current.dequeue()
      result.current.requeueFront(row.draft, row.modeId, {
        promptHandle: row.promptHandle,
      })
    })
    expect(result.current.queue[0].promptHandle).toBe("ph-1")
    const edited = {
      blocks: [{ type: "text" as const, text: "go right" }],
      displayText: "go right",
    }
    act(() => result.current.updateItem(result.current.queue[0].id, edited))
    expect(result.current.queue[0].draft).toEqual(edited)
    expect(result.current.queue[0].promptHandle).toBeUndefined()

    // A steer's late reroute never overwrites an edit saved meanwhile.
    const steered = result.current.queue[0]
    const saved = {
      blocks: [{ type: "text" as const, text: "go up" }],
      displayText: "go up",
    }
    act(() => result.current.updateItem(steered.id, saved))
    act(() =>
      result.current.holdItem(
        steered.id,
        draftFromDisplayCopy(display),
        "ph-9",
        steered.draft
      )
    )
    expect(result.current.queue[0].draft).toEqual(saved)
    expect(result.current.queue[0].promptHandle).toBeUndefined()
    // …and takes the row while it still holds what was steered.
    const current = result.current.queue[0]
    act(() =>
      result.current.holdItem(
        current.id,
        draftFromDisplayCopy(display),
        "ph-9",
        current.draft
      )
    )
    expect(result.current.queue[0].promptHandle).toBe("ph-9")

    // A plain row is queued exactly as before.
    act(() =>
      result.current.enqueue({ blocks: [], displayText: "plain" }, null)
    )
    expect(result.current.queue[1]).not.toHaveProperty("promptHandle")
  })

  it.each([
    ["a browser", "web", "acp_send_prompt"],
    ["the desktop", "tauri", "acp_prompt"],
  ] as const)("sends a queued handle from %s", async (_, mode, command) => {
    backend = createMockTransport({ mode })
    backend.answer(command, { kind: "admitted", conversationId: 12 })
    const queued = draftFromDisplayCopy(display)

    // What the flush hands the connection for a held row.
    const send = promptSendArgs(queued.blocks, {
      folderId: 3,
      conversationId: 12,
      clientMessageId: "optimistic-2",
      promptHandle: "ph-1",
    })
    await acpPromptOutcome("c-1", send.blocks, send.options)
    expect(backend.lastCall(command)?.args).toEqual({
      connectionId: "c-1",
      // The backend sends what it holds: the display copy stays home.
      blocks: [],
      folderId: 3,
      conversationId: 12,
      clientMessageId: "optimistic-2",
      promptHandle: "ph-1",
    })

    // A row without one goes out exactly as every send did.
    const plain = promptSendArgs([{ type: "text", text: "go left" }], {
      folderId: 3,
      conversationId: 12,
      clientMessageId: "optimistic-3",
    })
    await acpPromptOutcome("c-1", plain.blocks, plain.options)
    expect(backend.lastCall(command)?.args).toEqual({
      connectionId: "c-1",
      blocks: [{ type: "text", text: "go left" }],
      folderId: 3,
      conversationId: 12,
      clientMessageId: "optimistic-3",
    })
    expect(backend.commands()).toEqual([command, command])
  })

  it("keeps the draft and shows the reason of a denied prompt", async () => {
    const reason = "pushes to main need a passing pnpm test"
    backend.answer("submit_session_feedback", {
      kind: "denied",
      reason,
      extension: "acme.release",
    })
    const onSteer = steerThroughBackend()
    const onEnqueue = vi.fn()
    const { editor } = await mount(prompting({ onSteer, onEnqueue }))
    typeDraft(editor, "push to main")

    await clickSteer()
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(X3.steerDenied, {
        description: reason,
      })
    )
    // Nothing sent, nothing queued: the draft is still the user's.
    expect(onEnqueue).not.toHaveBeenCalled()
    expect(serializeDocToText(editor.state.doc)).toContain("push to main")
    cleanup()
    composerHandle.current = null

    // A send clears the composer the moment it leaves; refused, it comes back
    // whole (the conversation view hands its blocks back).
    const onSend = vi.fn()
    const sent = await mount({ onSend })
    typeDraft(sent.editor, "deploy PROJ-142")
    pressEnter(sent.editor)
    expect(onSend).toHaveBeenCalledTimes(1)
    await waitFor(() =>
      expect(serializeDocToText(sent.editor.state.doc)).not.toContain(
        "deploy PROJ-142"
      )
    )
    const [draft] = onSend.mock.calls[0]
    sent.view.rerender(
      tree({ onSend, injectContent: { handBack: draft.blocks } })
    )
    await waitFor(() =>
      expect(serializeDocToText(sent.editor.state.doc)).toContain(
        "deploy PROJ-142"
      )
    )
    expect(onSend).toHaveBeenCalledTimes(1)
  })

  it("queues a rerouted steer by handle", async () => {
    backend.answerOnce("submit_session_feedback", {
      kind: "rerouted",
      handle: "ph-7",
      display,
    })
    const onSteer = steerThroughBackend()
    const onEnqueue = vi.fn()
    const first = await mount(prompting({ onSteer, onEnqueue }))
    typeDraft(first.editor, "go left")

    await clickSteer()
    await waitFor(() => expect(onEnqueue).toHaveBeenCalledTimes(1))
    // The held prompt, not the draft.
    expect(onEnqueue).toHaveBeenCalledWith(
      { blocks: display.blocks, displayText: display.text },
      null,
      { promptHandle: "ph-7" }
    )
    expect(toast.info).toHaveBeenCalledWith(MI.steerQueuedInstead)
    await waitFor(() =>
      expect(serializeDocToText(first.editor.state.doc)).not.toContain(
        "go left"
      )
    )
    cleanup()
    composerHandle.current = null

    // Without a handle (nothing admitted: the switch is off) the text was for
    // the turn that is over: it stays where it is.
    backend.answerOnce("submit_session_feedback", {
      kind: "rerouted",
      handle: null,
      display: {
        text: "go right",
        blocks: [{ type: "text", text: "go right" }],
      },
    })
    const plainEnqueue = vi.fn()
    const second = await mount(prompting({ onSteer, onEnqueue: plainEnqueue }))
    typeDraft(second.editor, "go right")
    await clickSteer()
    await waitFor(() =>
      expect(toast.info).toHaveBeenCalledWith(enMessages.LiveFeedback.turnEnded)
    )
    expect(plainEnqueue).not.toHaveBeenCalled()
    expect(serializeDocToText(second.editor.state.doc)).toContain("go right")
  })

  it("fills the draft from requestComposerDraft without sending", async () => {
    const onSend = vi.fn()
    const { editor } = await mount({ onSend, conversationId: 12 })

    let taken = false
    act(() => {
      taken = requestComposerDraft(
        { kind: "conversation", conversationId: 12 },
        "summarize PROJ-142",
        "acme.board"
      )
    })
    expect(taken).toBe(true)
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toBe("summarize PROJ-142")
    )

    // Not this composer's: another conversation, or "the active one" while
    // this tab is not active.
    expect(
      requestComposerDraft({ kind: "conversation", conversationId: 13 }, "x")
    ).toBe(false)
    expect(requestComposerDraft({ kind: "active" }, "x")).toBe(false)

    // What the user wrote is never thrown away: the text goes after it.
    act(() => {
      requestComposerDraft(
        { kind: "conversation", conversationId: 12 },
        "and list the open bugs"
      )
    })
    await waitFor(() => {
      const text = serializeDocToText(editor.state.doc)
      expect(text).toContain("summarize PROJ-142")
      expect(text).toContain("and list the open bugs")
      expect(text.indexOf("summarize")).toBeLessThan(text.indexOf("and list"))
    })

    // Filled, never sent.
    expect(onSend).not.toHaveBeenCalled()
  })

  it("puts the removed slash command text back when the extension fails", async () => {
    // One active extension with a `/issue` command (plan §8.5).
    const jira = {
      instance: "acme.jira",
      activation: "a1",
      revision: { kind: "installed", contentSha256: "0".repeat(64) },
      version: "1.0.0",
      title: { en: "Jira" },
      media: {},
      themes: [],
      terminalThemes: [],
      quickMessages: [],
      automationTemplates: [],
      commands: [],
      panels: [],
      statusBar: [],
      navBadges: [],
      mounts: {
        slashCommands: [
          { id: "issue", name: "issue", title: { en: "Insert issue" } },
        ],
      },
    } as unknown as ExtensionContributions
    useExtensionsStore.setState({
      enabled: true,
      phase: "ready",
      extensions: new Map([[jira.instance, jira]]),
    })
    const failed = backend.defer("extensions_contrib_request")
    const onSend = vi.fn()
    const { editor } = await mount({ onSend, conversationId: 12 })
    typeDraft(editor, "Fix /iss")

    const row = await waitFor(() => {
      const found = document.querySelector<HTMLElement>(
        '[data-extension-slash-command="acme.jira/issue"]'
      )
      expect(found).not.toBeNull()
      return found as HTMLElement
    })
    fireEvent.mouseDown(row)
    // Removed first, then the extension is asked.
    await waitFor(() => expect(failed.called).toBe(true))
    expect(serializeDocToText(editor.state.doc)).not.toContain("/iss")
    expect(failed.call?.args).toMatchObject({
      instance: "acme.jira",
      kind: "slashCommand",
      id: "issue",
      input: { args: "", draft: "Fix /iss", conversationId: "12" },
    })

    // The extension fails: the error is shown and the text is back.
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    await act(async () => {
      failed.resolve({
        kind: "error",
        error: { code: -32603, message: "Jira is down" },
      })
    })
    await waitFor(() =>
      expect(serializeDocToText(editor.state.doc)).toBe("Fix /iss")
    )
    expect(toast.error).toHaveBeenCalledWith(
      "Jira could not run /issue",
      expect.objectContaining({ description: "Jira is down" })
    )
    error.mockRestore()
    expect(onSend).not.toHaveBeenCalled()
  })
})
