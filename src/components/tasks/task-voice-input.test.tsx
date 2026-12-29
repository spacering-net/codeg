/**
 * Dictating into the boxes of the task board: the real composer, editor and
 * dictation, with stand-ins for the microphone and the backend.
 */
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { createRef, type ReactElement } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import type { WorkTask } from "@/lib/types"
import type { FakeBackend as Backend } from "@/lib/voice/test-fakes"
import type { VoiceTranscript } from "@/lib/voice/types"

const h = vi.hoisted(() => ({
  backend: null as unknown as Backend,
  workTaskReturn: vi.fn(),
  workTaskGuide: vi.fn(),
  toast: Object.assign(vi.fn(), {
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    dismiss: vi.fn(),
  }),
}))

vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  workTaskReturn: h.workTaskReturn,
  workTaskGuide: h.workTaskGuide,
}))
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

// What else the composer reads; none of it is under test.
vi.mock("@/components/automations/use-agent-options", () => ({
  useAgentOptions: () => ({
    snapshot: null,
    loading: false,
    error: null,
    reload: vi.fn(),
    ensure: () => Promise.resolve(null),
  }),
}))
vi.mock("@/hooks/use-built-in-experts", () => ({ useBuiltInExperts: () => [] }))
vi.mock("@/hooks/use-built-in-science", () => ({ useBuiltInScience: () => [] }))
vi.mock("@/hooks/use-enabled-skill-ids", () => ({
  useEnabledSkillIds: () => ({
    enabledIds: new Set<string>(),
    providers: new Map(),
    providersKnown: true,
    ready: true,
    supported: true,
  }),
}))
vi.mock("@/hooks/use-agent-skills", () => ({ useAgentSkills: () => [] }))
vi.mock("@/components/chat/composer/use-reference-search", () => {
  const search = () => []
  return { useReferenceSearch: () => search }
})

import { resetVoiceControllerForTests } from "@/lib/voice/controller"
import { resetVoiceStoreForTests, useVoiceStore } from "@/lib/voice/store"
import { deferred, FakeBackend, FakeCapture } from "@/lib/voice/test-fakes"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

import { TaskFollowUpDialog } from "./task-follow-up-dialog"
import { TaskGuideBox } from "./task-guide-box"
import {
  TaskMessageComposer,
  type TaskMessageComposerHandle,
} from "./task-message-composer"

const words = enMessages.Voice

function task(overrides: Partial<WorkTask> = {}): WorkTask {
  return {
    id: 7,
    folder_id: 1,
    title: "Fix login",
    config: null,
    status: "review",
    run_seq: 3,
    archived_at: null,
    conversation_id: null,
    worktree_folder_id: null,
    ...overrides,
  } as WorkTask
}

const tree = (element: ReactElement) => (
  <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
    {element}
  </NextIntlClientProvider>
)

const microphone = () => screen.findByRole("button", { name: /^Voice input/ })
const sendButton = () => screen.getByRole("button", { name: "Send" })
const editor = () => document.querySelector(".ProseMirror") as HTMLElement

/** Records two seconds. */
async function speak() {
  await waitFor(() => expect(editor()).not.toBeNull(), { timeout: 5000 })
  await waitFor(() => expect(useVoiceStore.getState().status).not.toBeNull())
  fireEvent.click(await microphone())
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

beforeEach(() => {
  vi.clearAllMocks()
  window.localStorage.clear()
  h.backend = new FakeBackend()
  h.workTaskReturn.mockResolvedValue(undefined)
  h.workTaskGuide.mockResolvedValue("steered")
  FakeCapture.all = []
  resetVoiceControllerForTests()
  resetVoiceStoreForTests()
  resetAppWorkspaceStore()
  useAppWorkspaceStore.setState({
    allFolders: [{ id: 1, path: "/repo", default_agent_type: null }] as never,
  })
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null)
})

describe("dictating into a task's box", () => {
  it("sends once, when the text is in", async () => {
    const onOpenChange = vi.fn()
    render(
      tree(
        <TaskFollowUpDialog open onOpenChange={onOpenChange} task={task()} />
      )
    )
    const heard = hold()
    await speak()
    expect(h.backend.starts[0]?.hints).toEqual(["repo"])

    // Nothing is typed, but something will be.
    expect(sendButton()).toBeEnabled()
    fireEvent.click(sendButton())
    fireEvent.click(sendButton())
    await screen.findByText(words.bar.sendPending)
    expect(h.workTaskReturn).not.toHaveBeenCalled()
    expect(editor()).toHaveAttribute("contenteditable", "false")

    await heard()
    await waitFor(() => expect(h.workTaskReturn).toHaveBeenCalledTimes(1))
    expect(h.workTaskReturn).toHaveBeenCalledWith(
      7,
      "hello world",
      "revise",
      []
    )
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
    expect(h.workTaskReturn).toHaveBeenCalledTimes(1)
  })

  it("does the same for the send key", async () => {
    render(
      tree(<TaskFollowUpDialog open onOpenChange={() => {}} task={task()} />)
    )
    const heard = hold()
    await speak()
    fireEvent.keyDown(editor(), { key: "Enter", code: "Enter", keyCode: 13 })
    fireEvent.keyDown(editor(), { key: "Enter", code: "Enter", keyCode: 13 })
    await screen.findByText(words.bar.sendPending)
    expect(h.workTaskReturn).not.toHaveBeenCalled()

    await heard()
    await waitFor(() => expect(h.workTaskReturn).toHaveBeenCalledTimes(1))
    expect(h.workTaskReturn).toHaveBeenCalledWith(
      7,
      "hello world",
      "revise",
      []
    )
  })

  it("discards the recording on Escape and leaves the dialog open", async () => {
    const onOpenChange = vi.fn()
    render(
      tree(
        <TaskFollowUpDialog open onOpenChange={onOpenChange} task={task()} />
      )
    )
    await speak()
    fireEvent.keyDown(editor(), { key: "Escape" })
    fireEvent.keyUp(editor(), { key: "Escape" })
    await microphone()
    expect(FakeCapture.last.cancelled).toBe(true)
    expect(onOpenChange).not.toHaveBeenCalled()
    expect(screen.getByRole("dialog")).toBeInTheDocument()
    // Empty again, so there is nothing to send.
    await waitFor(() => expect(sendButton()).toBeDisabled())

    // The next one is the dialog's.
    fireEvent.keyDown(editor(), { key: "Escape" })
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it("sends nothing once the dialog was closed, and offers the text", async () => {
    const dialog = (open: boolean) =>
      tree(
        <TaskFollowUpDialog open={open} onOpenChange={() => {}} task={task()} />
      )
    const { rerender } = render(dialog(true))
    const heard = hold()
    await speak()
    fireEvent.click(sendButton())
    rerender(dialog(false))

    await heard()
    await waitFor(() =>
      expect(h.toast).toHaveBeenCalledWith(
        words.toasts.composerGone,
        expect.objectContaining({ description: "hello world" })
      )
    )
    expect(h.workTaskReturn).not.toHaveBeenCalled()
  })

  it("counts as closed while the closing is still animated", async () => {
    const ref = createRef<TaskMessageComposerHandle>()
    const onSubmit = vi.fn()
    const composer = (voiceOwner: string | null) =>
      tree(
        <TaskMessageComposer
          ref={ref}
          agentType="claude_code"
          folderPath="/repo"
          voiceOwner={voiceOwner}
          defaultText=""
          placeholder="What should change?"
          ariaLabel="Note"
          submitShortcut="enter"
          onChange={() => {}}
          onSubmit={onSubmit}
        />
      )
    const { rerender } = render(composer("task-restart:7"))
    const heard = hold()
    await speak()
    fireEvent.keyDown(editor(), { key: "Enter", code: "Enter", keyCode: 13 })
    rerender(composer(null))

    await heard()
    // Not into a box that is about to vanish.
    await waitFor(() => expect(h.toast).toHaveBeenCalledTimes(1))
    expect(ref.current?.getText()).toBe("")
    expect(onSubmit).not.toHaveBeenCalled()
  })

  it("guides a running task with the dictated text", async () => {
    render(tree(<TaskGuideBox task={task({ status: "running" })} />))
    const heard = hold()
    await speak()
    expect(sendButton()).toBeEnabled()
    fireEvent.click(sendButton())
    await heard()
    await waitFor(() => expect(h.workTaskGuide).toHaveBeenCalledTimes(1))
    expect(h.workTaskGuide).toHaveBeenCalledWith(7, "hello world", [], 3)
  })
})
