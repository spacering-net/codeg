/**
 * Dictating into a conversation's input box: the real box, editor and
 * dictation, with stand-ins for the microphone and the backend. How it is laid
 * out is `message-input.test.tsx`'s.
 */
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ComponentProps } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import enMessages from "@/i18n/messages/en.json"
import {
  clearMessageInputDraftV2,
  loadMessageInputDraftV2,
  saveMessageInputDraftV2,
} from "@/lib/message-input-draft"
import type { FakeBackend as Backend } from "@/lib/voice/test-fakes"
import type { VoiceTranscript } from "@/lib/voice/types"

import type { RichComposerHandle } from "./composer/rich-composer"

const h = vi.hoisted(() => ({
  backend: null as unknown as Backend,
  composer: null as RichComposerHandle | null,
  linkDown: false,
  toast: Object.assign(vi.fn(), {
    info: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    dismiss: vi.fn(),
  }),
}))

vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/lib/voice/api", async (original) => {
  type Api = Backend["api"]
  const names = [
    "voiceGetSettings",
    "voiceGetStatus",
    "voicePrepare",
    "voiceStart",
    "voiceAppend",
    "voiceFinish",
    "voiceCancel",
    "voicePolishPrepare",
    "voicePolish",
    "onVoiceModel",
    "onVoiceSettings",
  ] satisfies (keyof Api)[]
  const fakes = names.map((name) => [
    name,
    (...args: unknown[]) =>
      (h.backend.api[name] as unknown as (...args: unknown[]) => unknown)(
        ...args
      ),
  ])
  return {
    ...(await original<typeof import("@/lib/voice/api")>()),
    ...Object.fromEntries(fakes),
  }
})
vi.mock("@/lib/voice/capture", async () => {
  const { FakeCapture, FakeMicError } = await import("@/lib/voice/test-fakes")
  return {
    createVoiceCapture: () => new FakeCapture(),
    MicError: FakeMicError,
    micProblemNow: () => null,
  }
})
vi.mock("@/lib/voice/text", () => ({
  cleanTranscript: async (text: string) => text,
}))

// The real editor, its handle kept for the tests to type with.
vi.mock("./composer/rich-composer", async (original) => {
  const actual = await original<typeof import("./composer/rich-composer")>()
  const { createElement, forwardRef } = await import("react")
  const Captured = forwardRef<
    RichComposerHandle,
    ComponentProps<typeof actual.RichComposer>
  >((props, ref) =>
    createElement(actual.RichComposer, {
      ...props,
      ref: (handle: RichComposerHandle | null) => {
        h.composer = handle
        if (typeof ref === "function") ref(handle)
        else if (ref) ref.current = handle
      },
    })
  )
  Captured.displayName = "CapturedRichComposer"
  return { ...actual, RichComposer: Captured }
})

// What else the box reads; none of it is under test.
vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  getShellTransport: () => ({}),
}))
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  quickMessagesList: vi.fn(async () => []),
}))
vi.mock("@/hooks/use-shortcut-settings", () => ({
  useShortcutSettings: () => ({
    shortcuts: {
      send_message: "enter",
      newline_in_message: "shift+enter",
      voice_input: "mod+shift+d",
    },
  }),
}))
vi.mock("@/hooks/use-web-link", () => ({ useWebLinkDown: () => h.linkDown }))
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
vi.mock("@/hooks/use-open-file-target", () => ({
  useOpenFileTarget: () => async () => {},
}))
vi.mock("@/components/chat/composer/use-reference-search", () => ({
  useReferenceSearch: () => async () => [],
}))
vi.mock("@/components/chat/conversation-context-bar", () => ({
  ConversationContextBar: () => null,
  ConversationFolderBranchPicker: () => null,
  useConversationFolderBranchPickerVisible: () => false,
}))
vi.mock("./composer-context-usage", () => ({
  ComposerContextUsage: () => null,
}))
vi.mock("./composer-connection-status", () => ({
  ComposerConnectionStatus: () => null,
}))

import { resetVoiceControllerForTests } from "@/lib/voice/controller"
import { resetVoiceStoreForTests, useVoiceStore } from "@/lib/voice/store"
import {
  deferred,
  FakeBackend,
  FakeCapture,
  fakeSettings,
} from "@/lib/voice/test-fakes"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"
import { resetTabStore, useTabStore } from "@/stores/tab-store"

import { MessageInput } from "./message-input"

const words = enMessages.Voice
const MI = enMessages.Folder.chat.messageInput
const MQ = enMessages.Folder.chat.messageQueue

type Props = Partial<ComponentProps<typeof MessageInput>>

const box = (props: Props, hidden = false) => (
  <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
    <OverlayHostHiddenProvider hidden={hidden}>
      <MessageInput
        onSend={vi.fn()}
        promptCapabilities={{
          image: true,
          audio: false,
          embedded_context: true,
        }}
        {...props}
      />
    </OverlayHostHiddenProvider>
  </NextIntlClientProvider>
)

const editor = () => document.querySelector(".ProseMirror") as HTMLElement
const microphone = () => screen.queryByRole("button", { name: /^Voice input/ })
const pressEnter = () =>
  fireEvent.keyDown(editor(), { key: "Enter", code: "Enter", keyCode: 13 })

async function open(props: Props = {}) {
  const view = render(box(props))
  await waitFor(() => expect(h.composer?.getEditor()).toBeTruthy(), {
    timeout: 5000,
  })
  await waitFor(() => expect(useVoiceStore.getState().status).not.toBeNull())
  return {
    unmount: view.unmount,
    show: (next: Props, hidden?: boolean) => view.rerender(box(next, hidden)),
  }
}

function type(text: string) {
  act(() => {
    h.composer!.insertTextAtCursor(text)
  })
}

/** What was restored into the editor, with the caret after it. */
async function restored(text: string) {
  await waitFor(() => expect(editor()).toHaveTextContent(text))
  act(() => {
    const ed = h.composer!.getEditor()!
    ed.commands.setTextSelection(ed.state.doc.content.size - 1)
  })
}

/** Records two seconds. */
async function speak() {
  fireEvent.click(microphone()!)
  await act(async () => FakeCapture.last.open())
  await screen.findByRole("timer")
  await act(async () => FakeCapture.last.hear(2))
}

/** The recognition waits until the test says what was heard. */
function hold() {
  const heard = deferred<VoiceTranscript>()
  h.backend.recognize = () => heard.promise
  return (text = "hello world") =>
    act(async () => heard.resolve({ text, language: "en" }))
}

const offeredToCopy = () =>
  waitFor(() =>
    expect(h.toast).toHaveBeenCalledWith(
      words.toasts.composerGone,
      expect.objectContaining({ description: "hello world" })
    )
  )

const saved = (draftKey: string) =>
  JSON.stringify(loadMessageInputDraftV2(draftKey))

const DRAFT_KEYS = ["conv:7", "conv:9", "draft:t1", "canvas-draft:1"]

beforeEach(() => {
  vi.clearAllMocks()
  h.backend = new FakeBackend()
  h.linkDown = false
  FakeCapture.all = []
  DRAFT_KEYS.forEach(clearMessageInputDraftV2)
  window.localStorage.clear()
  resetVoiceControllerForTests()
  resetVoiceStoreForTests()
  resetTabStore()
  resetAppWorkspaceStore()
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null)
})
afterEach(() => {
  cleanup()
  h.composer = null
})

describe("sending while dictating", () => {
  it("sends an empty box once, when the text is in", async () => {
    const onSend = vi.fn()
    await open({ onSend })
    const heard = hold()
    expect(screen.queryByTitle(MI.send)).toBeNull()
    await speak()

    const send = screen.getByTitle(MI.send)
    expect(send).toBeEnabled()
    fireEvent.click(send)
    fireEvent.click(send)
    await screen.findByText(words.bar.sendPending)
    expect(editor()).toHaveAttribute("contenteditable", "false")
    expect(onSend).not.toHaveBeenCalled()

    await heard()
    await waitFor(() => expect(onSend).toHaveBeenCalledTimes(1))
    expect(onSend).toHaveBeenCalledWith(
      expect.objectContaining({ displayText: "hello world" }),
      null
    )
    await waitFor(() => expect(editor()).toHaveTextContent(/^$/))
    expect(editor()).toHaveAttribute("contenteditable", "true")
    expect(microphone()).toBeInTheDocument()
    expect(onSend).toHaveBeenCalledTimes(1)
    expect(h.toast).not.toHaveBeenCalled()
  })

  it("sends what is typed with it on the send key", async () => {
    const onSend = vi.fn()
    await open({ onSend })
    const heard = hold()
    type("fix")
    await speak()
    pressEnter()
    pressEnter()
    await heard()
    await waitFor(() => expect(onSend).toHaveBeenCalledTimes(1))
    expect(onSend.mock.calls[0][0].displayText).toBe("fix hello world")
  })

  it("only inserts the text when the tab is left meanwhile", async () => {
    const onSend = vi.fn()
    const { show } = await open({ onSend })
    const heard = hold()
    await speak()
    fireEvent.click(screen.getByTitle(MI.send))
    show({ onSend }, true)

    await heard()
    await waitFor(() => expect(editor()).toHaveTextContent("hello world"))
    expect(h.toast.warning).toHaveBeenCalledWith(words.toasts.notSent)
    expect(editor()).toHaveAttribute("contenteditable", "true")
    expect(onSend).not.toHaveBeenCalled()
  })

  it("keeps the text when nothing can be sent by then", async () => {
    const onSend = vi.fn()
    const { show } = await open({ onSend })
    const heard = hold()
    await speak()
    fireEvent.click(screen.getByTitle(MI.send))
    h.linkDown = true
    show({ onSend })

    await heard()
    await waitFor(() =>
      expect(h.toast.warning).toHaveBeenCalledWith(words.toasts.notSent)
    )
    expect(editor()).toHaveTextContent("hello world")
    expect(onSend).not.toHaveBeenCalled()
  })

  it("queues what was queued, though the turn ended meanwhile", async () => {
    const calls = { onSend: vi.fn(), onEnqueue: vi.fn(), onSteer: vi.fn() }
    const turn = { isPrompting: true, disabled: true, onCancel: vi.fn() }
    const { show } = await open({ ...calls, ...turn })
    const heard = hold()
    await speak()
    fireEvent.click(screen.getByTitle(MI.queueMessage))
    show(calls)

    await heard()
    await waitFor(() => expect(calls.onEnqueue).toHaveBeenCalledTimes(1))
    expect(calls.onEnqueue.mock.calls[0][0].displayText).toBe("hello world")
    expect(calls.onSend).not.toHaveBeenCalled()
  })

  it("steers the running turn with it", async () => {
    const user = userEvent.setup()
    const onSteer = vi.fn(async () => {})
    const onEnqueue = vi.fn()
    await open({
      isPrompting: true,
      disabled: true,
      onCancel: vi.fn(),
      onEnqueue,
      onSteer,
      steerChannel: "native",
    })
    const heard = hold()
    await speak()
    await user.click(screen.getByLabelText(MI.steerIntoTurn))
    await user.click(
      await screen.findByRole("menuitem", { name: MI.steerIntoTurn })
    )
    expect(onSteer).not.toHaveBeenCalled()

    await heard()
    await waitFor(() =>
      expect(onSteer).toHaveBeenCalledWith("hello world", undefined)
    )
    expect(onSteer).toHaveBeenCalledTimes(1)
    expect(onEnqueue).not.toHaveBeenCalled()
    await waitFor(() => expect(editor()).toHaveTextContent(/^$/))
  })
})

it.each([
  ["another folder is picked", { defaultPath: "/b", agentType: "codex" }],
  ["another agent is picked", { defaultPath: "/a", agentType: "claude_code" }],
] as const)("does not send when %s meanwhile", async (_, next) => {
  const onSend = vi.fn()
  const { show } = await open({ onSend, defaultPath: "/a", agentType: "codex" })
  const heard = hold()
  await speak()
  fireEvent.click(screen.getByTitle(MI.send))
  show({ onSend, ...next })
  await heard()
  await waitFor(() => expect(editor()).toHaveTextContent("hello world"))
  expect(onSend).not.toHaveBeenCalled()
  expect(h.toast.warning).toHaveBeenCalledWith(words.toasts.notSent)
})

it("does not send again while the key is held down", async () => {
  const onSend = vi.fn()
  await open({ onSend })
  type("fix")
  fireEvent.keyDown(editor(), {
    key: "Enter",
    code: "Enter",
    keyCode: 13,
    repeat: true,
  })
  expect(onSend).not.toHaveBeenCalled()
  pressEnter()
  expect(onSend).toHaveBeenCalledTimes(1)
})

describe("dictating into a queued message being edited", () => {
  const editing = {
    draftStorageKey: "conv:7",
    conversationId: 7,
    isEditingQueueItem: true,
    editingItemId: "q1",
    editingDraftText: "fix",
    onCancelQueueEdit: vi.fn(),
  }

  it("saves it with the text", async () => {
    const onSaveQueueEdit = vi.fn()
    const onSend = vi.fn()
    await open({ ...editing, onSaveQueueEdit, onSend })
    await restored("fix")
    const heard = hold()
    await speak()
    fireEvent.click(screen.getByTitle(MQ.saveEdit))
    expect(onSaveQueueEdit).not.toHaveBeenCalled()

    await heard()
    await waitFor(() => expect(onSaveQueueEdit).toHaveBeenCalledTimes(1))
    expect(onSaveQueueEdit.mock.calls[0][0].displayText).toBe("fix hello world")
    expect(onSend).not.toHaveBeenCalled()
  })

  it("puts nothing in the draft when the edit is left", async () => {
    useAppWorkspaceStore.setState({ conversations: [{ id: 7 }] as never })
    const { show } = await open(editing)
    await restored("fix")
    const heard = hold()
    await speak()
    show({ draftStorageKey: "conv:7", conversationId: 7 })

    await heard()
    await offeredToCopy()
    expect(editor()).not.toHaveTextContent("hello world")
    expect(saved("conv:7")).not.toContain("hello world")
  })
})

it("offers a text to copy when a queued message was opened meanwhile", async () => {
  useAppWorkspaceStore.setState({ conversations: [{ id: 7 }] as never })
  const draft = { draftStorageKey: "conv:7", conversationId: 7 }
  const { show } = await open(draft)
  const heard = hold()
  await speak()
  show({
    ...draft,
    isEditingQueueItem: true,
    editingItemId: "q1",
    editingDraftText: "fix",
    onCancelQueueEdit: vi.fn(),
  })

  await heard()
  await offeredToCopy()
  expect(h.toast).not.toHaveBeenCalledWith(words.toasts.savedToDraft)
})

describe("leaving while dictating", () => {
  it("adds the text to the draft, badges and all", async () => {
    useAppWorkspaceStore.setState({ conversations: [{ id: 7 }] as never })
    saveMessageInputDraftV2("conv:7", {
      type: "doc",
      content: [
        {
          type: "paragraph",
          content: [
            { type: "text", text: "see " },
            {
              type: "reference",
              attrs: {
                refType: "file",
                id: "src/app.ts",
                label: "app.ts",
                uri: "file:///repo/src/app.ts",
                meta: null,
              },
            },
          ],
        },
      ],
    })
    const { unmount } = await open({
      draftStorageKey: "conv:7",
      conversationId: 7,
    })
    await waitFor(() => expect(editor()).toHaveTextContent("app.ts"))
    const heard = hold()
    await speak()
    unmount()

    await heard()
    await waitFor(() =>
      expect(h.toast).toHaveBeenCalledWith(words.toasts.savedToDraft)
    )
    const draft = loadMessageInputDraftV2("conv:7")
    expect(draft).toMatchObject({
      kind: "doc",
      doc: {
        content: [
          {
            content: [
              { type: "text", text: "see " },
              {
                type: "reference",
                attrs: { id: "src/app.ts", uri: "file:///repo/src/app.ts" },
              },
            ],
          },
          {
            type: "paragraph",
            content: [{ type: "text", text: "hello world" }],
          },
        ],
      },
    })
  })

  it.each([
    [
      "the conversation is deleted",
      { draftStorageKey: "conv:7", conversationId: 7 },
    ],
    [
      "the new conversation's tab is closed",
      {
        draftStorageKey: "draft:t1",
        conversationId: null,
        attachmentTabId: "t1",
      },
    ],
    ["it is a canvas card", { draftStorageKey: "canvas-draft:1" }],
  ])("offers the text to copy when %s", async (_, props) => {
    const { unmount } = await open(props)
    const heard = hold()
    await speak()
    unmount()

    await heard()
    await offeredToCopy()
    expect(saved(props.draftStorageKey)).not.toContain("hello world")
  })

  it("goes on when a new conversation gets its id", async () => {
    useTabStore.setState({
      rawTabs: [{ id: "t1", conversationId: null }] as never,
    })
    const { show } = await open({
      draftStorageKey: "draft:t1",
      conversationId: null,
      attachmentTabId: "t1",
    })
    const heard = hold()
    await speak()
    show({
      draftStorageKey: "conv:9",
      conversationId: 9,
      attachmentTabId: "t1",
    })
    expect(FakeCapture.last.stopped).toBe(false)
    expect(screen.getByRole("timer")).toBeInTheDocument()

    fireEvent.click(screen.getByRole("button", { name: words.bar.finish }))
    await heard()
    await waitFor(() => expect(editor()).toHaveTextContent("hello world"))
    expect(h.toast).not.toHaveBeenCalled()
  })
})

it("tells the recognizer the project's name, not a worktree's", async () => {
  useAppWorkspaceStore.setState({
    allFolders: [
      { id: 1, name: "codeg", path: "/codeg", parent_id: null },
      { id: 2, name: "task-1", path: "/codeg-task-1", parent_id: 1 },
    ] as never,
  })
  await open({ defaultPath: "/codeg-task-1" })
  await speak()
  expect(h.backend.starts[0].hints).toEqual(["codeg"])
})

it("is the box it was with voice input off", async () => {
  h.backend.settings = fakeSettings({ enabled: false })
  const onSend = vi.fn()
  await open({ onSend })
  await waitFor(() => expect(microphone()).toBeNull())
  expect(screen.getByTitle(MI.send)).toBeDisabled()
  type("hello")
  pressEnter()
  expect(onSend).toHaveBeenCalledTimes(1)
  expect(onSend.mock.calls[0][0].displayText).toBe("hello")
  await waitFor(() => expect(editor()).toHaveTextContent(/^$/))
  expect(editor()).toHaveAttribute("contenteditable", "true")
})
