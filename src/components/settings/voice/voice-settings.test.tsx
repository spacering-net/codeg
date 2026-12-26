import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import type { AssistantAgentConfig, ModelProviderInfo } from "@/lib/types"
import type { VoiceModel, VoiceSettings, VoiceStatus } from "@/lib/voice/types"

const mode = vi.hoisted(() => ({ desktop: true, remote: false }))
vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  isDesktop: () => mode.desktop,
  isRemoteDesktopMode: () => mode.remote,
  getShellTransport: () => ({}),
}))

const voice = vi.hoisted(() => ({
  voiceGetStatus: vi.fn(),
  voiceGetSettings: vi.fn(),
  voiceSetSettings: vi.fn(),
  voiceModelDownload: vi.fn(),
  voiceModelCancel: vi.fn(),
  voiceModelDelete: vi.fn(),
  voiceCloudTest: vi.fn(),
  voiceMicPermission: vi.fn(),
  voiceOpenMicSettings: vi.fn(),
  onVoiceModel: vi.fn(),
  onVoiceSettings: vi.fn(),
}))
vi.mock("@/lib/voice/api", async (original) => ({
  ...(await original<typeof import("@/lib/voice/api")>()),
  ...voice,
}))

const mic = vi.hoisted(() => ({
  listMicrophones: vi.fn(),
  micProblemNow: vi.fn(),
}))
vi.mock("@/lib/voice/capture", async (original) => ({
  ...(await original<typeof import("@/lib/voice/capture")>()),
  ...mic,
}))

const api = vi.hoisted(() => ({ listModelProviders: vi.fn() }))
vi.mock("@/lib/api", () => ({}))
vi.mock("@/lib/api/model-providers", () => api)
vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  listSources: async () => [
    testSources("codex", [
      testSource("codex"),
      testSource("codex@work", "Work"),
    ]),
  ],
}))
const push = vi.hoisted(() => vi.fn())
vi.mock("next/navigation", () => ({ useRouter: () => ({ push }) }))
const toast = vi.hoisted(() => ({ error: vi.fn(), success: vi.fn() }))
vi.mock("sonner", () => ({ toast }))

// The picker asks the agent for its options; it has a test of its own.
const picked = vi.hoisted(() => ({ agent: null as unknown }))
vi.mock("./polish-agent-dialog", () => ({
  PolishAgentDialog: ({
    onPick,
  }: {
    onPick: (agent: AssistantAgentConfig) => void
  }) => (
    <button onClick={() => onPick(picked.agent as AssistantAgentConfig)}>
      Pick it
    </button>
  ),
}))

vi.setConfig({ testTimeout: 20_000 })

import {
  testSource,
  testSources,
} from "@/components/agents/source-picker/test-fixtures"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import { readVoiceDevicePrefs } from "@/lib/voice/device-prefs"
import { resetVoiceStoreForTests } from "@/lib/voice/store"

import { VoiceSettingsPage } from "./voice-settings"

const NANO = "cohere-transcribe-2-nano-q8"
const QWEN = "qwen3-asr-0.6b-q8"

function model(id: string, overrides: Partial<VoiceModel> = {}): VoiceModel {
  return {
    id,
    name: id === NANO ? "Nano" : "Qwen",
    size: 100 * 1024 * 1024,
    languages: id === NANO ? ["en", "de"] : ["en", "zh", "yue"],
    hotwords: id === QWEN,
    license: "Apache 2.0",
    sourceUrl: `https://huggingface.co/x/${id}`,
    state: "absent",
    received: 0,
    error: null,
    ...overrides,
  }
}

function agent(type: string, name: string): AssistantAgentConfig {
  return {
    agent_type: type as AssistantAgentConfig["agent_type"],
    agent_options: { mode_id: null, config_values: { model: "small" } },
    label_snapshot: {
      agent: name,
      mode: null,
      options: [
        { id: "model", kind: "select", name: "Model", value_label: "Small" },
      ],
    },
  }
}

const PROVIDERS = [
  {
    id: 3,
    name: "OpenAI",
    endpoints: [
      { protocol: "openai_responses", baseUrl: "https://other.example/v1" },
      { protocol: "openai_chat", baseUrl: "https://api.openai.com/v1" },
    ],
  },
  {
    id: 4,
    name: "Claude only",
    endpoints: [
      { protocol: "anthropic_messages", baseUrl: "https://a.example" },
    ],
  },
] as ModelProviderInfo[]

let settings: VoiceSettings
let status: VoiceStatus

beforeEach(() => {
  vi.clearAllMocks()
  resetVoiceStoreForTests()
  localStorage.clear()
  mode.desktop = true
  mode.remote = false
  settings = {
    enabled: true,
    engine: "local",
    local: { modelId: null, gpu: true, idleMinutes: 15 },
    cloud: { providerId: null, model: "" },
    language: null,
    removeFillers: true,
    terms: [{ word: "worktree", heard: ["word tree"] }],
    polish: {
      enabled: false,
      agent: null,
      instructions: "",
      consentedAgent: null,
    },
  }
  status = {
    engine: "local",
    ready: false,
    problem: "model_missing",
    engineInstalled: true,
    gpuExpected: false,
    loaded: null,
    models: [model(NANO), model(QWEN)],
    cloud: null,
  }
  voice.voiceGetSettings.mockImplementation(async () => settings)
  voice.voiceGetStatus.mockImplementation(async () => status)
  voice.voiceSetSettings.mockImplementation(async (next: VoiceSettings) => {
    settings = next
    return next
  })
  voice.voiceModelDownload.mockResolvedValue(undefined)
  voice.voiceModelCancel.mockResolvedValue(undefined)
  voice.voiceModelDelete.mockResolvedValue(undefined)
  voice.voiceMicPermission.mockResolvedValue("granted")
  voice.voiceOpenMicSettings.mockResolvedValue(undefined)
  voice.onVoiceModel.mockResolvedValue(() => {})
  voice.onVoiceSettings.mockResolvedValue(() => {})
  mic.micProblemNow.mockReturnValue(null)
  mic.listMicrophones.mockResolvedValue([
    { deviceId: "a", label: "Built-in" },
    { deviceId: "b", label: "Headset" },
  ])
  api.listModelProviders.mockResolvedValue(PROVIDERS)
})

async function mount(wrap: (node: ReactNode) => ReactNode = (node) => node) {
  const view = render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {wrap(<VoiceSettingsPage />)}
    </NextIntlClientProvider>
  )
  await screen.findByRole("switch", { name: "Enable voice input" })
  return view
}

type User = ReturnType<typeof userEvent.setup>

async function choose(user: User, label: string | RegExp, option: string) {
  await user.click(screen.getByRole("combobox", { name: label }))
  const list = await screen.findByRole("listbox")
  await user.click(await within(list).findByRole("option", { name: option }))
}

const heading = (name: string) => screen.queryByRole("heading", { name })
const button = (name: string | RegExp) => screen.getByRole("button", { name })

describe("VoiceSettingsPage", () => {
  it("shows every group on the desktop", async () => {
    await mount()
    for (const name of [
      "Enable voice input",
      "Recognition",
      "Speech models",
      "Text",
      "Polish with an agent",
      "Microphone and shortcut",
      "Try it",
    ]) {
      expect(heading(name)).toBeInTheDocument()
    }
    // Only the chosen engine's.
    expect(heading("Cloud service")).toBeNull()
    expect(screen.getByRole("radio", { name: "On this machine" })).toBeChecked()
    expect(
      screen.getByRole("combobox", { name: /^Shortcut/ })
    ).toBeInTheDocument()
  })

  it("leaves the shortcut out on a phone, and calls the machine a server", async () => {
    mode.desktop = false
    await mount((node) => <MobileUiProvider>{node}</MobileUiProvider>)
    expect(
      screen.getByRole("combobox", { name: "Microphone" })
    ).toBeInTheDocument()
    expect(screen.queryByRole("combobox", { name: /^Shortcut/ })).toBeNull()
    expect(
      screen.queryByRole("button", { name: "Change the shortcut" })
    ).toBeNull()
    expect(screen.getByRole("radio", { name: "On the server" })).toBeChecked()
    expect(heading("Try it")).toBeInTheDocument()
  })

  it("says when the settings cannot be read, and tries again", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {})
    voice.voiceGetSettings.mockRejectedValue(new Error("offline"))
    const user = userEvent.setup()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <VoiceSettingsPage />
      </NextIntlClientProvider>
    )
    expect(await screen.findByRole("alert")).toHaveTextContent("offline")
    voice.voiceGetSettings.mockImplementation(async () => settings)
    await user.click(button("Try again"))
    expect(
      await screen.findByRole("radiogroup", { name: "Recognition" })
    ).toBeInTheDocument()
  })

  it("is one switch while off, and comes back as it was", async () => {
    settings.enabled = false
    settings.engine = "cloud"
    const user = userEvent.setup()
    await mount()
    const enable = screen.getByRole("switch", { name: "Enable voice input" })
    expect(enable).not.toBeChecked()
    expect(screen.getAllByRole("heading", { level: 2 })).toHaveLength(1)
    expect(screen.queryByRole("radiogroup")).toBeNull()

    await user.click(enable)
    expect(await screen.findByRole("radio", { name: "Cloud" })).toBeChecked()
    expect(heading("Cloud service")).toBeInTheDocument()
    expect(heading("Speech models")).toBeNull()

    await user.click(enable)
    await waitFor(() => expect(screen.queryByRole("radiogroup")).toBeNull())
    expect(settings).toMatchObject({ enabled: false, engine: "cloud" })
  })

  it("asks only what recognizes until that is chosen", async () => {
    settings.engine = null
    const user = userEvent.setup()
    await mount()
    expect(heading("Recognition")).toBeInTheDocument()
    expect(heading("Text")).toBeNull()
    expect(heading("Try it")).toBeNull()
    await user.click(screen.getByRole("radio", { name: "On this machine" }))
    expect(
      await screen.findByRole("heading", { name: "Speech models" })
    ).toBeInTheDocument()
    expect(heading("Text")).toBeInTheDocument()
  })

  it("can be tried only once it would work, and says what is missing", async () => {
    await mount()
    expect(button("Record")).toBeDisabled()
    expect(
      screen.getByText(enMessages.Voice.errors.model_missing)
    ).toBeInTheDocument()
    status = { ...status, ready: true, problem: null }
    await act(async () => voice.onVoiceSettings.mock.calls[0][0]())
    expect(button("Record")).toBeEnabled()
    expect(screen.queryByText(enMessages.Voice.errors.model_missing)).toBeNull()
  })

  it("does not offer a remote workspace's providers and agents", async () => {
    mode.remote = true
    settings.engine = "cloud"
    settings.cloud = { providerId: 3, model: "whisper-1" }
    status.cloud = {
      providerName: "My OpenAI",
      host: "api.openai.com",
      model: "whisper-1",
    }
    await mount()
    expect(
      screen.getByText(/Voice input runs on this computer/)
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("combobox", { name: "Model provider" })
    ).toBeNull()
    expect(screen.getByText("My OpenAI")).toBeInTheDocument()
    expect(heading("Polish with an agent")).toBeNull()
    expect(api.listModelProviders).not.toHaveBeenCalled()
  })
})

describe("the engine", () => {
  it("is saved as it is chosen, with a model that is here already", async () => {
    settings.engine = null
    status.models = [model(NANO), model(QWEN, { state: "ready" })]
    const user = userEvent.setup()
    await mount()
    expect(screen.getByRole("radio", { name: "Cloud" })).not.toBeChecked()
    const local = screen.getByRole("radio", { name: "On this machine" })
    expect(local).not.toBeChecked()
    await user.click(local)
    await waitFor(() => expect(local).toBeChecked())
    expect(settings.engine).toBe("local")
    expect(settings.local.modelId).toBe(QWEN)
  })
})

describe("the models", () => {
  it("downloads one, and uses it when there is none that works", async () => {
    const user = userEvent.setup()
    await mount()
    expect(screen.getByText("Recommended")).toBeInTheDocument()
    await user.click(screen.getAllByRole("button", { name: "Download" })[0])
    expect(voice.voiceModelDownload).toHaveBeenCalledWith(NANO)
    await waitFor(() => expect(settings.local.modelId).toBe(NANO))
  })

  it("shows how far a download is, and cancels it", async () => {
    status.models = [
      model(NANO, { state: "downloading", received: 25 * 1024 * 1024 }),
      model(QWEN, { state: "verifying" }),
    ]
    const user = userEvent.setup()
    await mount()
    expect(screen.getByRole("progressbar", { name: "Nano" })).toBeVisible()
    expect(screen.getByText("25 MB of 100 MB")).toBeInTheDocument()
    expect(screen.getByText("Checking…")).toBeInTheDocument()
    await user.click(screen.getAllByRole("button", { name: "Cancel" })[0])
    expect(voice.voiceModelCancel).toHaveBeenCalledWith(NANO)
  })

  it("follows the progress as it is told", async () => {
    await mount()
    const tell = voice.onVoiceModel.mock.calls[0][0] as (m: VoiceModel) => void
    const moved = model(NANO, {
      state: "downloading",
      received: 50 * 1024 * 1024,
    })
    status = { ...status, models: [moved, model(QWEN)] }
    act(() => tell(moved))
    expect(await screen.findByText("50 MB of 100 MB")).toBeInTheDocument()
  })

  it("says why a download failed, and tries again", async () => {
    status.models = [model(NANO, { state: "failed", error: "disk_full" })]
    const user = userEvent.setup()
    await mount()
    expect(screen.getByText("Not enough disk space.")).toBeInTheDocument()
    await user.click(button("Try again"))
    expect(voice.voiceModelDownload).toHaveBeenCalledWith(NANO)
  })

  it("marks the one in use, what it runs on, and switches", async () => {
    settings.local.modelId = NANO
    status.models = [
      model(NANO, { state: "ready" }),
      model(QWEN, { state: "ready" }),
    ]
    status.loaded = {
      modelId: NANO,
      backend: "metal",
      version: "1",
      loadMs: 900,
    }
    const user = userEvent.setup()
    await mount()
    expect(screen.getByText("In use")).toBeInTheDocument()
    expect(screen.getByText("Running on: Metal")).toBeInTheDocument()
    await user.click(button("Use"))
    await waitFor(() => expect(settings.local.modelId).toBe(QWEN))
  })

  it("deletes one after asking, and says when it is in use", async () => {
    status.models = [model(NANO, { state: "ready" })]
    voice.voiceModelDelete.mockRejectedValueOnce({
      code: "already_exists",
      message: "in use",
      i18n_key: "voice.model_in_use",
    })
    const user = userEvent.setup()
    await mount()
    await user.click(button("Delete Nano?"))
    expect(voice.voiceModelDelete).not.toHaveBeenCalled()
    const dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("This frees 100 MB.")
    await user.click(within(dialog).getByRole("button", { name: "Delete" }))
    expect(voice.voiceModelDelete).toHaveBeenCalledWith(NANO)
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        "The model is in use. Try again in a moment."
      )
    )
  })

  it("offers no download without an engine", async () => {
    status.engineInstalled = false
    await mount()
    expect(
      screen.getByText("This installation has no speech engine.")
    ).toBeInTheDocument()
    for (const download of screen.getAllByRole("button", {
      name: "Download",
    })) {
      expect(download).toBeDisabled()
    }
  })

  it("saves the graphics switch and the idle time", async () => {
    const user = userEvent.setup()
    await mount()
    await user.click(
      screen.getByRole("switch", { name: "Graphics acceleration" })
    )
    await choose(user, "Free the memory after", "Never")
    await waitFor(() =>
      expect(settings.local).toEqual({
        modelId: null,
        gpu: false,
        idleMinutes: 0,
      })
    )
  })
})

describe("the cloud", () => {
  beforeEach(() => {
    settings.engine = "cloud"
  })

  it("saves the provider and says where recordings go", async () => {
    const user = userEvent.setup()
    await mount()
    const provider = screen.getByRole("combobox", { name: "Model provider" })
    await waitFor(() => expect(provider).toBeEnabled())
    await user.click(provider)
    const list = await screen.findByRole("listbox")
    // One without an OpenAI address is no use.
    expect(within(list).getAllByRole("option")).toHaveLength(1)
    await user.click(within(list).getByRole("option", { name: "OpenAI" }))
    expect(
      await screen.findByText("Recordings are sent to api.openai.com.")
    ).toBeInTheDocument()
    expect(settings.cloud.providerId).toBe(3)
  })

  it("tests what is typed and shows what was recognized", async () => {
    settings.cloud.providerId = 3
    voice.voiceCloudTest.mockResolvedValue({
      text: " Testing, one, two, three. ",
      language: "en",
    })
    const user = userEvent.setup()
    await mount()
    const test = button("Test")
    expect(test).toBeDisabled()
    await user.type(screen.getByRole("textbox", { name: "Model" }), "whisper-1")
    await user.click(test)
    expect(voice.voiceCloudTest).toHaveBeenCalledWith({
      providerId: 3,
      model: "whisper-1",
    })
    expect(
      await screen.findByText(
        "It works. Recognized: “Testing, one, two, three.”"
      )
    ).toBeInTheDocument()
    await waitFor(() => expect(settings.cloud.model).toBe("whisper-1"))

    // The result was another model's.
    await user.type(screen.getByRole("textbox", { name: "Model" }), "x")
    expect(screen.queryByText(/It works/)).toBeNull()
  })

  it("says why a test failed", async () => {
    settings.cloud = { providerId: 3, model: "whisper-1" }
    voice.voiceCloudTest.mockRejectedValue({
      code: "task_execution_failed",
      message: "401",
      i18n_key: "voice.unauthorized",
    })
    const user = userEvent.setup()
    await mount()
    await user.click(button("Test"))
    expect(
      await screen.findByText("The provider did not accept the API key.")
    ).toBeInTheDocument()
  })
})

describe("the text", () => {
  it("offers the chosen model's languages by name", async () => {
    settings.local.modelId = NANO
    const user = userEvent.setup()
    await mount()
    await user.click(
      screen.getByRole("combobox", { name: "Language you speak" })
    )
    const list = await screen.findByRole("listbox")
    expect(
      within(list)
        .getAllByRole("option")
        .map((option) => option.textContent)
    ).toEqual(["Automatic", "English", "German"])
    await user.click(within(list).getByRole("option", { name: "German" }))
    await waitFor(() => expect(settings.language).toBe("de"))
  })

  it("saves the terms when the field is left", async () => {
    const user = userEvent.setup()
    await mount()
    const terms = screen.getByRole("textbox", { name: "Your terms" })
    expect(terms).toHaveValue("worktree = word tree")
    await user.type(terms, "{Enter}Tauri=tory,towery")
    await user.tab()
    await waitFor(() =>
      expect(settings.terms).toEqual([
        { word: "worktree", heard: ["word tree"] },
        { word: "Tauri", heard: ["tory", "towery"] },
      ])
    )
    // Written the way it is stored.
    await waitFor(() =>
      expect(terms).toHaveValue("worktree = word tree\nTauri = tory, towery")
    )
  })

  it("says when there are too many terms, and leaves them to be cut", async () => {
    const user = userEvent.setup()
    await mount()
    const terms = screen.getByRole("textbox", { name: "Your terms" })
    const text = Array.from({ length: 101 }, (_, i) => `w${i}`).join("\n")
    await user.clear(terms)
    await user.click(terms)
    await user.paste(text)
    expect(screen.getByText("At most 100 terms are kept.")).toBeInTheDocument()
    await user.tab()
    await waitFor(() => expect(settings.terms).toHaveLength(100))
    expect(terms).toHaveValue(text)
  })
})

describe("polishing", () => {
  const toggle = () =>
    screen.getByRole("switch", { name: "Polish dictated text" })

  it("cannot be turned on without an agent", async () => {
    await mount()
    expect(toggle()).toBeDisabled()
    expect(
      screen.getByText("Choose an agent for polishing first.")
    ).toBeInTheDocument()
  })

  it("is turned on only once the agent was agreed to", async () => {
    settings.polish.agent = agent("codex", "Codex")
    const user = userEvent.setup()
    await mount()
    await user.click(toggle())
    let dialog = await screen.findByRole("alertdialog")
    expect(dialog).toHaveTextContent("Send dictated text to Codex?")
    expect(dialog).toHaveTextContent("Codex (Small)")
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }))
    expect(voice.voiceSetSettings).not.toHaveBeenCalled()

    await user.click(toggle())
    dialog = await screen.findByRole("alertdialog")
    await user.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() => expect(toggle()).toBeChecked())
    expect(settings.polish).toMatchObject({
      enabled: true,
      consentedAgent: "codex",
    })

    // Off and on again: already agreed to.
    await user.click(toggle())
    await waitFor(() => expect(toggle()).not.toBeChecked())
    await user.click(toggle())
    await waitFor(() => expect(toggle()).toBeChecked())
    expect(screen.queryByRole("alertdialog")).toBeNull()
  })

  it("asks again before another agent takes over", async () => {
    settings.polish = {
      ...settings.polish,
      enabled: true,
      agent: agent("codex", "Codex"),
      consentedAgent: "codex",
    }
    picked.agent = agent("claude_code", "Claude Code")
    const user = userEvent.setup()
    await mount()
    const pickAgain = async () => {
      await user.click(button("Agent and model"))
      await user.click(button("Pick it"))
      return screen.findByRole("alertdialog")
    }
    let dialog = await pickAgain()
    expect(dialog).toHaveTextContent("Send dictated text to Claude Code?")
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }))
    expect(settings.polish.agent?.agent_type).toBe("codex")

    dialog = await pickAgain()
    await user.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() =>
      expect(settings.polish).toMatchObject({
        enabled: true,
        agent: { agent_type: "claude_code" },
        consentedAgent: "claude_code",
      })
    )
  })

  it("asks again before another source of the agent takes over", async () => {
    settings.polish = {
      ...settings.polish,
      enabled: true,
      agent: agent("codex", "Codex"),
      consentedAgent: "codex",
    }
    picked.agent = { ...agent("codex", "Codex"), agent_instance: "codex@work" }
    const user = userEvent.setup()
    await mount()
    await user.click(button("Agent and model"))
    await user.click(button("Pick it"))
    const dialog = await screen.findByRole("alertdialog")
    await waitFor(() =>
      expect(dialog).toHaveTextContent("Send dictated text to Codex · Work?")
    )
    expect(voice.voiceSetSettings).not.toHaveBeenCalled()
    await user.click(within(dialog).getByRole("button", { name: "Turn on" }))
    await waitFor(() =>
      expect(settings.polish).toMatchObject({
        enabled: true,
        agent: { agent_type: "codex", agent_instance: "codex@work" },
        consentedAgent: "codex@work",
      })
    )
  })

  it("does not ask while it is off", async () => {
    picked.agent = agent("codex", "Codex")
    const user = userEvent.setup()
    await mount()
    await user.click(button("Agent and model"))
    await user.click(button("Pick it"))
    await waitFor(() => expect(toggle()).toBeEnabled())
    expect(settings.polish).toMatchObject({
      enabled: false,
      consentedAgent: null,
    })
    expect(screen.queryByRole("alertdialog")).toBeNull()
  })
})

describe("the microphone", () => {
  it("is kept on this device, by id and name", async () => {
    const user = userEvent.setup()
    await mount()
    await choose(user, "Microphone", "Headset")
    expect(readVoiceDevicePrefs().mic).toEqual({
      deviceId: "b",
      label: "Headset",
    })
    await choose(user, /^Shortcut/, "Hold to talk")
    expect(readVoiceDevicePrefs().shortcutMode).toBe("hold")
    expect(voice.voiceSetSettings).not.toHaveBeenCalled()
  })

  it("asks for permission where the browser names none", async () => {
    mic.listMicrophones.mockImplementation(
      async (options?: { request?: boolean }) =>
        options?.request ? [{ deviceId: "a", label: "Built-in" }] : []
    )
    const user = userEvent.setup()
    await mount()
    await user.click(
      await screen.findByRole("button", { name: "Allow the microphone" })
    )
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Allow the microphone" })
      ).toBeNull()
    )
    await choose(user, "Microphone", "Built-in")
    expect(readVoiceDevicePrefs().mic?.deviceId).toBe("a")
  })

  it("leads to the system's settings where it was denied", async () => {
    voice.voiceMicPermission.mockResolvedValue("denied")
    const user = userEvent.setup()
    await mount()
    await user.click(
      await screen.findByRole("button", { name: "Open system settings" })
    )
    expect(voice.voiceOpenMicSettings).toHaveBeenCalled()
  })

  it("says why there can be none", async () => {
    mic.micProblemNow.mockReturnValue("mic_insecure")
    await mount()
    expect(
      await screen.findByText(/do not allow the microphone on plain http/)
    ).toBeInTheDocument()
    expect(
      screen.queryByRole("button", { name: "Allow the microphone" })
    ).toBeNull()
  })

  it("leads to the shortcut's settings", async () => {
    const user = userEvent.setup()
    await mount()
    await user.click(button("Change the shortcut"))
    expect(push).toHaveBeenCalledWith("/settings/shortcuts")
  })
})
