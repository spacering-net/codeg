// Dictating to the assistant's box: the box and `useComposerVoice` for real,
// over a stand-in editor, microphone and backend.

import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import {
  forwardRef,
  useEffect,
  useImperativeHandle,
  useRef,
  useState,
} from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type {
  PersonalAgentInfo,
  PersonalAgentStatus,
  RosterEntry,
} from "@/lib/types"
import type { FakeBackend as Backend } from "@/lib/voice/test-fakes"

const h = vi.hoisted(() => ({
  backend: null as unknown as Backend,
  send: vi.fn(),
  toast: Object.assign(vi.fn(), {
    message: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    success: vi.fn(),
    dismiss: vi.fn(),
  }),
}))

vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/lib/api", () => ({ personalAgentSend: h.send }))
vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  getShellTransport: () => ({}),
}))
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
vi.mock("@/hooks/use-web-link", () => ({ useWebLinkDown: () => false }))
vi.mock("@/hooks/use-shortcut-settings", () => ({
  useShortcutSettings: () => ({ shortcuts: { voice_input: "mod+shift+d" } }),
}))
vi.mock("@/contexts/personal-agent-context", () => ({
  useBotId: () => null,
  usePersonalAgentSwitch: () => ({ switching: false, to: null }),
}))
vi.mock("./quote-bar", () => ({ QuoteBar: () => <div data-quote="" /> }))

// A plain text field stands in for the editor; a dictated text goes to its
// end, whether it can be typed in or not.
vi.mock("@/components/chat/composer/rich-composer", () => ({
  RichComposer: forwardRef(function Stub(
    props: {
      ariaLabel?: string
      disabled?: boolean
      onChange?: (text: string) => void
      onSubmit?: () => void
      onReady?: () => void
      onFocus?: () => void
    },
    ref
  ) {
    // Read at once, as the editor's own state is.
    const current = useRef("")
    const [text, setTextState] = useState("")
    const { onChange, onReady } = props
    useImperativeHandle(ref, () => {
      const setText = (next: string) => {
        current.current = next
        setTextState(next)
        onChange?.(next)
      }
      return {
        getText: () => current.current,
        isEmpty: () => current.current === "",
        setText,
        setDoc: (doc: { content?: { content?: { text?: string }[] }[] }) =>
          setText(
            (doc.content ?? [])
              .map((p) => (p.content ?? []).map((n) => n.text ?? "").join(""))
              .join("\n")
          ),
        getJSON: () => ({
          type: "doc",
          content: current.current.split("\n").map((line) => ({
            type: "paragraph",
            content: line ? [{ type: "text", text: line }] : [],
          })),
        }),
        clear: () => setText(""),
        focus: () => {},
        getEditor: () => null,
        beginDictation: () => ({
          insert: async (dictated: string) => {
            const before = current.current
            setText(before ? `${before} ${dictated}` : dictated)
            return true
          },
          context: () => ({ before: "", after: "" }),
          release: () => {},
        }),
      }
    }, [onChange])
    useEffect(() => onReady?.(), [onReady])
    return (
      <textarea
        aria-label={props.ariaLabel}
        disabled={props.disabled}
        value={text}
        onFocus={props.onFocus}
        onKeyDown={(e) => {
          if (e.key === "Enter") props.onSubmit?.()
        }}
        onChange={(e) => {
          current.current = e.target.value
          setTextState(e.target.value)
          props.onChange?.(e.target.value)
        }}
      />
    )
  }),
}))
vi.mock("@/components/chat/composer/composer-add-menu", () => ({
  ComposerAddMenu: () => <button type="button">add</button>,
}))
vi.mock("@/components/chat/composer/use-composer-attachments", () => ({
  useComposerAttachments: () => ({
    attachments: [],
    imageAttachments: [],
    embeddedPayloadsRef: { current: new Map() },
    hasUploadingImage: false,
    imagePromptBlocks: () => [],
    clearAttachments: () => {},
    setAttachments: () => {},
    containerDragProps: {},
    isDragActive: false,
    showNativePaperclip: true,
    removeAttachment: () => {},
  }),
}))
vi.mock("@/components/chat/composer/use-reference-search", () => ({
  useReferenceSearch: () => ({}),
}))
vi.mock("@/components/chat/composer/use-composer-mention-labels", () => ({
  useComposerMentionLabels: () => ({ groupLabels: {}, uiLabels: {} }),
}))
vi.mock("@/components/chat/composer/use-composer-chrome-focus", () => ({
  useComposerChromeFocus: () => ({}),
}))

import {
  buildPersonalAgentDraftStorageKey,
  clearMessageInputDraftV2,
  loadMessageInputDraftV2,
} from "@/lib/message-input-draft"
import { resetVoiceControllerForTests } from "@/lib/voice/controller"
import { resetVoiceStoreForTests, useVoiceStore } from "@/lib/voice/store"
import {
  deferred,
  FakeBackend,
  FakeCapture,
  fakeSettings,
} from "@/lib/voice/test-fakes"
import type { VoiceTranscript } from "@/lib/voice/types"
import { usePersonalAgentRoster } from "@/stores/personal-agent-roster-store"
import { usePersonalAgentUi } from "@/stores/personal-agent-ui-store"

import { PersonalAgentComposer } from "./composer"

const words = enMessages.Voice

const draftKey = (id: number) =>
  buildPersonalAgentDraftStorageKey({ id, uid: null })
const storedText = (id: number) => {
  const loaded = loadMessageInputDraftV2(draftKey(id))
  if (loaded?.kind !== "doc") return null
  return (loaded.doc.content ?? [])
    .map((p) => (p.content ?? []).map((n) => n.text ?? "").join(""))
    .join("\n")
}

/** The page's box, one per assistant (keyed by them), as the page draws it. */
function Page({
  id = 1,
  quoting = null,
  hidden = false,
}: {
  id?: number
  quoting?: number | null
  hidden?: boolean
}) {
  return (
    <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
      <OverlayHostHiddenProvider hidden={hidden}>
        <PersonalAgentComposer
          key={id}
          agent={{ id, uid: null, workdir: "/tmp/pa" } as PersonalAgentInfo}
          agentName="Aide"
          status={{ engine: "here", turn: null } as PersonalAgentStatus}
          quoting={quoting}
          onClearQuote={() => {}}
        />
      </OverlayHostHiddenProvider>
    </NextIntlClientProvider>
  )
}

const box = () =>
  screen.getByRole("textbox", {
    name: "Message to your personal agent",
  }) as HTMLTextAreaElement
const sendButton = () => screen.getByRole("button", { name: "Send" })
const microphone = () => screen.queryByRole("button", { name: /^Voice input/ })
const bar = () => screen.queryByRole("group", { name: words.bar.label })

const pass = () =>
  act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })

/** Draws the page, with the voice settings read. */
async function open(page = <Page />) {
  const view = render(page)
  await waitFor(() => expect(useVoiceStore.getState().status).not.toBeNull())
  await pass()
  return view
}

async function speak() {
  fireEvent.click(microphone()!)
  FakeCapture.last.open()
  await pass()
  act(() => FakeCapture.last.hear(2))
  await pass()
}

/** The recognition, answered when the test says so. */
function holdRecognition() {
  const answer = deferred<VoiceTranscript>()
  h.backend.recognize = () => answer.promise
  return async (text: string) => {
    answer.resolve({ text, language: "en" })
    await pass()
  }
}

beforeEach(() => {
  // jsdom has no canvas; the waveform draws nothing then.
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null)
  h.backend = new FakeBackend()
  h.send.mockReset().mockResolvedValue({ id: 9 })
  h.toast.mockReset()
  h.toast.warning.mockReset()
  FakeCapture.all = []
  window.localStorage.clear()
  for (const id of [1, 2]) clearMessageInputDraftV2(draftKey(id))
  resetVoiceControllerForTests()
  resetVoiceStoreForTests()
  usePersonalAgentRoster.setState({ entries: null })
  usePersonalAgentUi.setState({
    pendingAnswer: {},
    answerSending: {},
    composerSending: {},
  })
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

describe("dictating to the assistant's box", () => {
  it("shows the microphone, and the bar in its place while recording", async () => {
    await open()
    expect(microphone()).toBeEnabled()
    expect(bar()).toBeNull()
    expect(sendButton()).toBeDisabled()
    const editor = box()

    await speak()
    expect(bar()!.closest(".codeg-composer-chrome")).not.toBeNull()
    expect(microphone()).toBeNull()
    expect(screen.queryByRole("button", { name: "add" })).toBeNull()
    expect(sendButton()).toBeEnabled()
    // The same editor, still to be typed in.
    expect(box()).toBe(editor)
    expect(editor).toBeEnabled()

    fireEvent.click(screen.getByRole("button", { name: words.bar.finish }))
    await waitFor(() => expect(box().value).toBe("hello world"))
    await waitFor(() => expect(bar()).toBeNull())
    expect(microphone()).toBeEnabled()
    expect(h.send).not.toHaveBeenCalled()
  })

  it("sends an empty box once, when the dictated text is in", async () => {
    const answer = holdRecognition()
    await open()
    await speak()
    fireEvent.click(sendButton())
    // Locked until then, for the page's cards too.
    expect(box()).toBeDisabled()
    expect(sendButton()).toBeDisabled()
    expect(usePersonalAgentUi.getState().composerSending[1]).toBe(true)
    await pass()
    expect(h.send).not.toHaveBeenCalled()

    await answer("ship it")
    await waitFor(() => expect(box()).toBeEnabled())
    expect(h.send).toHaveBeenCalledOnce()
    expect(h.send).toHaveBeenCalledWith("ship it", [], null, null, null, null)
    expect(box().value).toBe("")
    expect(storedText(1)).toBeNull()
  })

  it("sends what is typed with it, to what was quoted when Enter was pressed", async () => {
    const answer = holdRecognition()
    const { rerender } = await open(<Page quoting={40} />)
    fireEvent.change(box(), { target: { value: "please" } })
    await speak()
    fireEvent.keyDown(box(), { key: "Enter" })
    rerender(<Page quoting={null} />)
    await answer("ship it")
    await waitFor(() => expect(h.send).toHaveBeenCalledOnce())
    expect(h.send).toHaveBeenCalledWith(
      "please ship it",
      [],
      40,
      null,
      null,
      null
    )
  })

  it("puts the text in the draft of the assistant that was left, unsent", async () => {
    const answer = holdRecognition()
    const { rerender } = await open()
    fireEvent.change(box(), { target: { value: "half" } })
    await speak()
    fireEvent.click(sendButton())
    rerender(<Page id={2} />)
    await answer("a thought")
    await waitFor(() => expect(storedText(1)).toBe("half\na thought"))
    expect(h.toast).toHaveBeenCalledWith(words.toasts.savedToDraft)
    expect(box().value).toBe("")
    expect(storedText(2)).toBeNull()
    expect(h.send).not.toHaveBeenCalled()

    rerender(<Page id={1} />)
    await waitFor(() => expect(box().value).toBe("half\na thought"))
  })

  it("puts the text in the box when the owner is back already", async () => {
    const answer = holdRecognition()
    const { rerender } = await open()
    fireEvent.change(box(), { target: { value: "half" } })
    await speak()
    rerender(<Page id={2} />)
    rerender(<Page id={1} />)
    await waitFor(() => expect(box().value).toBe("half"))
    await answer("a thought")
    await waitFor(() => expect(box().value).toBe("half a thought"))
    expect(h.toast).not.toHaveBeenCalled()
    expect(h.send).not.toHaveBeenCalled()
  })

  it("offers the text to copy when the assistant was deleted", async () => {
    const answer = holdRecognition()
    const { rerender } = await open()
    await speak()
    rerender(<Page id={2} />)
    usePersonalAgentRoster.setState({ entries: [{ id: 2 } as RosterEntry] })
    await answer("a thought")
    await waitFor(() =>
      expect(h.toast).toHaveBeenCalledWith(
        words.toasts.composerGone,
        expect.objectContaining({ description: "a thought" })
      )
    )
    expect(storedText(1)).toBeNull()
  })

  it("does not send from behind another screen", async () => {
    const answer = holdRecognition()
    const { rerender } = await open()
    await speak()
    fireEvent.click(sendButton())
    rerender(<Page hidden />)
    await answer("a thought")
    await waitFor(() => expect(box().value).toBe("a thought"))
    expect(h.toast.warning).toHaveBeenCalledWith(words.toasts.notSent)
    expect(h.send).not.toHaveBeenCalled()
    expect(box()).toBeEnabled()
  })

  it("loads the engine as a phone's box takes the focus", async () => {
    await open(
      <MobileUiProvider>
        <Page />
      </MobileUiProvider>
    )
    const prepare = vi.fn(async () => {})
    h.backend.prepare = prepare
    fireEvent.focus(box())
    expect(prepare).toHaveBeenCalledOnce()
  })

  it("is the box it was with voice input off", async () => {
    h.backend.settings = fakeSettings({ enabled: false })
    await open()
    expect(microphone()).toBeNull()
    expect(bar()).toBeNull()
    expect(screen.getByRole("button", { name: "add" })).toBeEnabled()
    expect(sendButton()).toBeDisabled()
    fireEvent.change(box(), { target: { value: "hello" } })
    expect(sendButton()).toBeEnabled()
    fireEvent.click(sendButton())
    await waitFor(() => expect(box().value).toBe(""))
    expect(h.send).toHaveBeenCalledOnce()
    expect(h.send).toHaveBeenCalledWith("hello", [], null, null, null, null)
  })
})
