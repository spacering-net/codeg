/** Dictating the prompt of an automation, and saving meanwhile. */
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { fakeVoice } from "@/components/chat/composer/voice/fake-voice"
import enMessages from "@/i18n/messages/en.json"
import type { AutomationDraft } from "@/lib/types"
import type {
  ComposerVoice,
  ComposerVoiceOptions,
} from "@/lib/voice/use-composer-voice"
import {
  resetAppWorkspaceStore,
  useAppWorkspaceStore,
} from "@/stores/app-workspace-store"

const h = vi.hoisted(() => ({
  voice: null as unknown as ComposerVoice,
  options: null as ComposerVoiceOptions | null,
}))

vi.mock("@/lib/voice/use-composer-voice", () => ({
  useComposerVoice: (options: ComposerVoiceOptions) => {
    h.options = options
    return h.voice
  },
}))
vi.mock("@/lib/api", async (original) => ({
  ...(await original<typeof import("@/lib/api")>()),
  automationComputeNextRun: () => Promise.resolve(null),
}))
vi.mock("@/components/chat/agent-selector", () => ({
  AgentSelector: () => <div />,
}))
vi.mock("@/components/shared/folder-select", () => ({
  FolderSelect: () => <div />,
}))
vi.mock("./cron-builder-dialog", () => ({ CronBuilderDialog: () => null }))
vi.mock("./agent-config-section", async (original) => ({
  ...(await original<typeof import("./agent-config-section")>()),
  AgentConfigSection: () => <div data-testid="agent-config" />,
}))
vi.mock("./use-agent-options", () => ({
  useAgentOptions: () => ({
    snapshot: null,
    snapshotAgentType: null,
    current: true,
    loading: false,
    error: null,
    reload: vi.fn(),
    ensure: () => Promise.resolve(null),
  }),
}))
vi.mock("@/hooks/use-agent-skills", () => ({ useAgentSkills: () => [] }))
vi.mock("@/components/chat/composer/use-reference-search", () => {
  const search = () => []
  return { useReferenceSearch: () => search }
})

import { AutomationEditor } from "./automation-editor"

const words = enMessages.Automations
const microphone = () => screen.queryByRole("button", { name: /^Voice input/ })
const prompt = () => document.querySelector(".ProseMirror") as HTMLElement

const tree = (onSubmit: (draft: AutomationDraft) => Promise<void>) => (
  <NextIntlClientProvider locale="en" timeZone="UTC" messages={enMessages}>
    <AutomationEditor
      automation={null}
      onSubmit={onSubmit}
      onCancel={() => {}}
    />
  </NextIntlClientProvider>
)

async function mount() {
  const onSubmit = vi.fn(() => Promise.resolve())
  const view = render(tree(onSubmit))
  await waitFor(() => expect(prompt()).not.toBeNull(), { timeout: 5000 })
  fireEvent.change(screen.getByLabelText(words.name), {
    target: { value: "Nightly sweep" },
  })
  return { onSubmit, again: () => view.rerender(tree(onSubmit)) }
}

/** What a dictation does once it has the text. */
const insert = (text: string) =>
  act(async () => {
    await h.options?.editorRef.current?.beginDictation()?.insert(text)
  })

const save = () =>
  fireEvent.click(screen.getByRole("button", { name: words.save }))

beforeEach(() => {
  h.voice = fakeVoice()
  h.options = null
  resetAppWorkspaceStore()
  const folders = [
    { id: 1, name: "repo", path: "/repo", parent_id: null, kind: "regular" },
  ] as never
  useAppWorkspaceStore.setState({ folders, allFolders: folders })
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null)
})

describe("AutomationEditor voice input", () => {
  it("shows the microphone beside the agent's settings", async () => {
    await mount()
    expect(microphone()?.closest(".codeg-composer-chrome")).not.toBeNull()
    expect(screen.getByTestId("agent-config")).toBeInTheDocument()
    expect(h.options?.ownerKey).toMatch(/^automation:.+/)
    expect(h.options?.hints).toEqual(["repo"])
  })

  it("is as before with voice input off", async () => {
    h.voice = fakeVoice({ visible: false })
    const { onSubmit } = await mount()
    expect(microphone()).toBeNull()
    await insert("sweep the logs")
    save()
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1))
  })

  it("gives the row to the bar while recording", async () => {
    h.voice = fakeVoice({ phase: "recording", startedAt: Date.now() })
    await mount()
    const bar = screen.getByRole("group", { name: "Voice input" })
    expect(bar.closest(".codeg-composer-chrome")).not.toBeNull()
    expect(screen.queryByTestId("agent-config")).toBeNull()
  })

  it("saves with the dictated text, once it is in", async () => {
    let send: (() => void) | null = null
    h.voice = fakeVoice({
      phase: "recording",
      interceptSend: (pending) => {
        send ??= pending
        return true
      },
    })
    const { onSubmit, again } = await mount()
    save()
    expect(onSubmit).not.toHaveBeenCalled()
    expect(screen.queryByRole("alert")).toBeNull()

    h.voice = { ...h.voice, phase: "transcribing", sendPending: true }
    again()
    await waitFor(() =>
      expect(prompt()).toHaveAttribute("contenteditable", "false")
    )

    await insert("sweep the logs")
    await act(async () => send?.())
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1))
    expect(onSubmit).toHaveBeenCalledWith(
      expect.objectContaining({
        config: expect.objectContaining({ display_text: "sweep the logs" }),
      })
    )
  })
})
