import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import { MobileUiProvider } from "@/contexts/mobile-ui-context"
import enMessages from "@/i18n/messages/en.json"
import type { IntlLocale } from "@/lib/i18n"
import { resetVoiceStoreForTests, useVoiceStore } from "@/lib/voice/store"
import type {
  MicProblem,
  VoiceModel,
  VoiceSettings,
  VoiceStatus,
} from "@/lib/voice/types"
import type { ComposerVoice } from "@/lib/voice/use-composer-voice"

import { fakeVoice } from "./fake-voice"
import { VoiceButton } from "./voice-button"

const env = vi.hoisted(() => ({
  desktop: true,
  micProblem: null as unknown,
  settings: null as unknown,
  status: null as unknown,
  sayModel: (() => {}) as (model: unknown) => void,
}))
const openSettingsWindow = vi.hoisted(() => vi.fn(() => Promise.resolve()))
const voiceModelDownload = vi.hoisted(() => vi.fn())
const voiceModelCancel = vi.hoisted(() => vi.fn(() => Promise.resolve()))
const voiceSetSettings = vi.hoisted(() => vi.fn())

vi.mock("@/lib/api", () => ({ openSettingsWindow }))
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isDesktop: () => env.desktop,
  getShellTransport: () => ({}),
}))
vi.mock("@/hooks/use-is-mac", () => ({ useIsMac: () => false }))
vi.mock("@/lib/voice/capture", () => ({
  micProblemNow: () => env.micProblem,
}))
vi.mock("@/lib/voice/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/voice/api")>()),
  voiceGetSettings: () => Promise.resolve(env.settings),
  voiceGetStatus: () => Promise.resolve(env.status),
  voiceSetSettings,
  voiceModelDownload,
  voiceModelCancel,
  onVoiceSettings: () => Promise.resolve(() => {}),
  onVoiceModel: (handler: (model: unknown) => void) => {
    env.sayModel = handler
    return Promise.resolve(() => {})
  },
}))

const NANO = "cohere-transcribe-2-nano-q8"
const QWEN = "qwen3-asr-0.6b-q8"
const MB = 1024 * 1024

const model = (id: string, changes: Partial<VoiceModel> = {}): VoiceModel => ({
  id,
  name: id === NANO ? "Cohere Nano" : id === QWEN ? "Qwen3-ASR" : id,
  size: 200 * MB,
  languages: ["en"],
  hotwords: false,
  license: "Apache-2.0",
  sourceUrl: "https://example.com",
  state: "absent",
  received: 0,
  error: null,
  ...changes,
})

const SETTINGS: VoiceSettings = {
  enabled: true,
  engine: null,
  local: { modelId: null, gpu: true, idleMinutes: 15 },
  cloud: { providerId: null, model: "" },
  language: null,
  removeFillers: true,
  terms: [],
  polish: {
    enabled: false,
    agent: null,
    instructions: "",
    consentedAgent: null,
  },
}

const STATUS: VoiceStatus = {
  engine: null,
  ready: false,
  problem: "not_configured",
  engineInstalled: true,
  gpuExpected: true,
  loaded: null,
  models: [model(NANO), model(QWEN)],
  cloud: null,
}

/** What the backend holds, and what the page read of it. */
function backend(
  status: Partial<VoiceStatus> = {},
  settings: Partial<VoiceSettings> = {}
) {
  env.settings = { ...SETTINGS, ...settings }
  env.status = { ...STATUS, ...status }
  useVoiceStore.setState({
    settings: env.settings as VoiceSettings,
    status: env.status as VoiceStatus,
  })
}

/** A model changes on the backend, which says so. */
async function modelIs(changed: VoiceModel) {
  const status = env.status as VoiceStatus
  env.status = {
    ...status,
    models: status.models.map((m) => (m.id === changed.id ? changed : m)),
  }
  await act(async () => env.sayModel(changed))
}

interface ShowOptions {
  locale?: IntlLocale
  phone?: boolean
}

async function show(
  changes: Partial<ComposerVoice> = {},
  { locale = "en", phone = false }: ShowOptions = {}
) {
  const voice = fakeVoice(changes)
  const button = <VoiceButton voice={voice} />
  const view = render(
    <NextIntlClientProvider locale={locale} messages={enMessages}>
      {phone ? <MobileUiProvider>{button}</MobileUiProvider> : button}
    </NextIntlClientProvider>
  )
  // The store reads both once the first caller is there.
  await act(async () => {})
  return { voice, ...view }
}

const showSetup = (options?: ShowOptions) => show({ setupOpen: true }, options)
const microphone = () => screen.getByRole("button", { name: /^Voice input/ })
const button = (name: string) => screen.getByRole("button", { name })
const noButton = (name: string) =>
  expect(screen.queryByRole("button", { name })).toBeNull()

beforeEach(() => {
  env.desktop = true
  env.micProblem = null
  window.localStorage.clear()
  vi.clearAllMocks()
  voiceModelDownload.mockImplementation((id: string) =>
    Promise.resolve(model(id, { state: "downloading" }))
  )
  voiceSetSettings.mockImplementation((settings: VoiceSettings) => {
    env.settings = settings
    env.status = {
      ...(env.status as VoiceStatus),
      engine: settings.engine,
      ready: true,
      problem: null,
    }
    return Promise.resolve(settings)
  })
  resetVoiceStoreForTests()
  backend()
})

afterEach(cleanup)

describe("VoiceButton", () => {
  it("is not there when voice input is off, nor beside the bar", async () => {
    await show({ visible: false })
    expect(screen.queryByRole("button")).toBeNull()
    cleanup()
    await show({ phase: "recording" })
    expect(screen.queryByRole("button")).toBeNull()
  })

  it("names its shortcut, except on a phone or without one", async () => {
    await show()
    expect(microphone()).toHaveAttribute("title", "Voice input (Ctrl+Shift+D)")
    cleanup()
    await show({}, { phone: true })
    expect(microphone()).toHaveAttribute("title", "Voice input")
  })

  it("loads the engine when the pointer or the focus comes near", async () => {
    const { voice } = await show()
    fireEvent.pointerEnter(microphone())
    expect(voice.prewarm).toHaveBeenCalledTimes(1)
    act(() => microphone().focus())
    expect(voice.prewarm).toHaveBeenCalledTimes(2)
  })

  it("starts, and leaves the caret in the editor", async () => {
    const { voice } = await show()
    expect(fireEvent.mouseDown(microphone())).toBe(false)
    fireEvent.click(microphone())
    expect(voice.start).toHaveBeenCalledOnce()
    // The panel is `start`'s to open.
    expect(voice.setSetupOpen).not.toHaveBeenCalled()
  })

  it("stays where it cannot record, and says why", async () => {
    env.micProblem = "mic_unsupported" satisfies MicProblem
    const { voice } = await show()
    expect(microphone()).toHaveAttribute(
      "title",
      "Voice input is not available: This browser cannot record."
    )
    fireEvent.click(microphone())
    expect(voice.start).toHaveBeenCalledOnce()
  })

  it("does nothing while the composer takes no input", async () => {
    await show({ disabled: true })
    expect(microphone()).toBeDisabled()
  })
})

describe("the first-use panel", () => {
  it("closes from the button", async () => {
    const { voice } = await showSetup()
    fireEvent.click(microphone())
    expect(voice.setSetupOpen).toHaveBeenCalledWith(false)
    expect(voice.start).not.toHaveBeenCalled()
  })

  it("keeps its clicks from the composer", async () => {
    const onPointerDown = vi.fn()
    render(
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <div onPointerDown={onPointerDown} onClick={onPointerDown}>
          <VoiceButton voice={fakeVoice({ setupOpen: true })} />
        </div>
      </NextIntlClientProvider>
    )
    await act(async () => {})
    fireEvent.pointerDown(screen.getByText("Set up voice input"))
    fireEvent.click(screen.getByText("Set up voice input"))
    expect(onPointerDown).not.toHaveBeenCalled()
  })

  it("recommends the all-round model, with its size", async () => {
    await showSetup()
    expect(
      screen.getByText(
        "Recordings stay on this machine. Cohere Nano, 200 MB to download."
      )
    ).toBeInTheDocument()
    expect(screen.getByText("Recommended")).toBeInTheDocument()
  })

  it("recommends the one better at Chinese in Chinese", async () => {
    await showSetup({ locale: "zh-CN" })
    expect(screen.getByText(/Qwen3-ASR/)).toBeInTheDocument()
  })

  it("speaks of the server in a browser", async () => {
    env.desktop = false
    await showSetup()
    expect(screen.getByText("On the server")).toBeInTheDocument()
    expect(screen.getByText(/go to your Codeg server/)).toBeInTheDocument()
  })

  it("downloads, shows how far it is, and uses the model", async () => {
    await showSetup()
    fireEvent.click(button("Download"))
    await waitFor(() => expect(voiceModelDownload).toHaveBeenCalledWith(NANO))
    await modelIs(model(NANO, { state: "downloading", received: 50 * MB }))
    expect(screen.getByText("Downloading 50 MB of 200 MB")).toBeInTheDocument()
    await modelIs(model(NANO, { state: "verifying", received: 200 * MB }))
    expect(screen.getByText("Checking the download…")).toBeInTheDocument()
    noButton("Cancel")
    await modelIs(model(NANO, { state: "ready", received: 200 * MB }))
    expect(voiceSetSettings).toHaveBeenCalledExactlyOnceWith({
      ...SETTINGS,
      engine: "local",
      local: { ...SETTINGS.local, modelId: NANO },
    })
    expect(
      await screen.findByText(
        "Voice input is ready. Press the microphone to start."
      )
    ).toBeInTheDocument()
  })

  it("uses the model also when the panel was closed meanwhile", async () => {
    const { unmount } = await showSetup()
    fireEvent.click(button("Download"))
    await waitFor(() => expect(voiceModelDownload).toHaveBeenCalled())
    await modelIs(model(NANO, { state: "downloading" }))
    unmount()
    await modelIs(model(NANO, { state: "ready" }))
    expect(voiceSetSettings).toHaveBeenCalledOnce()
  })

  it("does not undo what was chosen in the settings meanwhile", async () => {
    await showSetup()
    fireEvent.click(button("Download"))
    await waitFor(() => expect(voiceModelDownload).toHaveBeenCalled())
    await modelIs(model(NANO, { state: "downloading" }))
    act(() =>
      useVoiceStore.setState({ settings: { ...SETTINGS, engine: "cloud" } })
    )
    await modelIs(model(NANO, { state: "ready" }))
    expect(voiceSetSettings).not.toHaveBeenCalled()
  })

  it("cancels a download, which then chooses nothing", async () => {
    await showSetup()
    fireEvent.click(button("Download"))
    await waitFor(() => expect(voiceModelDownload).toHaveBeenCalled())
    await modelIs(model(NANO, { state: "downloading" }))
    fireEvent.click(button("Cancel"))
    expect(voiceModelCancel).toHaveBeenCalledWith(NANO)
    await modelIs(model(NANO))
    expect(button("Download")).toBeInTheDocument()
    // Downloaded from the settings page later: not this panel's choice.
    await modelIs(model(NANO, { state: "ready" }))
    expect(voiceSetSettings).not.toHaveBeenCalled()
  })

  it("says why a download failed and tries again", async () => {
    backend({
      models: [
        model(NANO, { state: "failed", error: "disk_full" }),
        model(QWEN),
      ],
    })
    await showSetup()
    expect(screen.getByRole("alert")).toHaveTextContent("Not enough disk space")
    fireEvent.click(button("Try again"))
    await waitFor(() => expect(voiceModelDownload).toHaveBeenCalledWith(NANO))
  })

  it("says when the download could not even start", async () => {
    voiceModelDownload.mockRejectedValue(new Error("offline"))
    await showSetup()
    fireEvent.click(button("Download"))
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Could not connect."
    )
    expect(button("Try again")).toBeEnabled()
  })

  it("uses a model that is here rather than download another", async () => {
    backend({ models: [model(NANO), model(QWEN, { state: "ready" })] })
    await showSetup()
    expect(screen.getByText("Qwen3-ASR is ready.")).toBeInTheDocument()
    fireEvent.click(button("Use it"))
    await waitFor(() =>
      expect(voiceSetSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          engine: "local",
          local: expect.objectContaining({ modelId: QWEN }),
        })
      )
    )
  })

  it("leads to the cloud where there is no engine", async () => {
    backend({ engineInstalled: false, problem: "engine_missing" })
    const { voice } = await showSetup()
    expect(
      screen.getByText("This installation has no speech engine.")
    ).toBeInTheDocument()
    noButton("Download")
    fireEvent.click(button("Set up"))
    expect(openSettingsWindow).toHaveBeenCalledWith("voice")
    expect(voice.setSetupOpen).toHaveBeenCalledWith(false)
  })

  it("says what is wrong with an engine chosen before", async () => {
    backend(
      { engine: "cloud", problem: "unauthorized" },
      { ...SETTINGS, engine: "cloud" }
    )
    await showSetup()
    expect(screen.getByRole("alert")).toHaveTextContent(
      "The provider did not accept the API key."
    )
  })

  it("waits for the settings", async () => {
    useVoiceStore.setState({ settings: null, status: null })
    env.settings = null
    env.status = null
    await showSetup()
    expect(screen.getByText("Set up voice input")).toBeInTheDocument()
    noButton("Set up")
  })
})
