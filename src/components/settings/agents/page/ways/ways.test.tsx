import { fireEvent, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { useState } from "react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { acpUpdateHermesConfig, listProviderModels } from "@/lib/api"
import type { AcpAgentInfo, AgentType, GrokSettings } from "@/lib/types"

import {
  agentInfo,
  agentPage,
  configWritten,
  showSection,
} from "../test-fixtures"
import type { AgentPage } from "../use-agents"
import { useOtherWays } from "."
import { WayDialog, WaySecret } from "./way-dialog"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  acpUpdateHermesConfig: vi.fn(),
  listProviderModels: vi.fn(),
}))

const KEY = "••••a1b2"

function OtherWays() {
  const { ways, editor } = useOtherWays()
  return (
    <>
      {ways.map((way) => (
        <button key={way.id} type="button" onClick={way.open}>
          {way.label}
        </button>
      ))}
      {editor}
    </>
  )
}

/** Opens the agent's own way. */
function openWay(agent: Partial<AcpAgentInfo>, more: Partial<AgentPage> = {}) {
  const page = agentPage(agentInfo(agent), more)
  const view = showSection(page, <OtherWays />)
  fireEvent.click(screen.getByRole("button"))
  return { page, ...view }
}

const save = () => fireEvent.click(screen.getByRole("button", { name: "Save" }))

const type = (label: string | RegExp, value: string) =>
  fireEvent.change(screen.getByLabelText(label, { selector: "input" }), {
    target: { value },
  })

/** The editor closes once what it holds is stored. */
const stored = () =>
  waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())

beforeEach(() => {
  vi.clearAllMocks()
  vi.spyOn(console, "error").mockImplementation(() => {})
  vi.mocked(acpUpdateHermesConfig).mockResolvedValue(undefined)
  vi.mocked(listProviderModels).mockResolvedValue({
    url: "https://gateway.example/v1/models",
    models: [{ id: "grok-4.7" }, { id: "extra-a" }, { id: "extra-b" }],
  })
})

describe("useOtherWays", () => {
  it.each<[AgentType, string]>([
    ["antigravity", "Gemini API key or Agent Platform"],
    ["cline", "X’s own providers"],
    ["gemini", "Vertex AI"],
    ["grok", "A model on your own endpoint"],
    ["hermes", "X’s own providers"],
    ["kimi_code", "X’s own providers"],
    ["open_claw", "OpenClaw Gateway"],
    ["open_code", "X’s own providers"],
    ["pi", "X’s own providers"],
  ])("names what only %s has", (agent_type, label) => {
    showSection(agentPage(agentInfo({ agent_type, name: "X" })), <OtherWays />)
    expect(screen.getByRole("button", { name: label })).toBeInTheDocument()
  })

  it("has nothing for an agent with no way of its own", () => {
    showSection(agentPage(agentInfo({ agent_type: "codex" })), <OtherWays />)
    expect(screen.queryByRole("button")).toBeNull()
  })
})

describe("WayDialog", () => {
  function showDialog(props: Partial<Parameters<typeof WayDialog>[0]>) {
    const onClose = vi.fn()
    showSection(
      agentPage(agentInfo()),
      <WayDialog title="Way" onClose={onClose} {...props}>
        <input aria-label="field" />
      </WayDialog>
    )
    return { onClose }
  }

  it("says what is missing once Save was tried, and stores nothing", () => {
    const onSave = vi.fn(async () => {})
    showDialog({ problem: "Enter a model ID.", onSave })
    expect(screen.queryByText("Enter a model ID.")).toBeNull()
    save()
    expect(screen.getByText("Enter a model ID.")).toBeInTheDocument()
    expect(onSave).not.toHaveBeenCalled()
  })

  it("closes once it is stored, and stays with the reason when that failed", async () => {
    const onSave = vi.fn(async () => {})
    onSave.mockRejectedValueOnce(new Error("disk full"))
    const { onClose } = showDialog({ onSave })
    save()
    expect(await screen.findByText(/disk full/)).toBeInTheDocument()
    expect(onClose).not.toHaveBeenCalled()
    save()
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1))
  })

  it("has only a way out when changes are stored as they are made", () => {
    const { onClose } = showDialog({})
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull()
    // The dialog's own button in its corner is called that too.
    fireEvent.click(screen.getAllByRole("button", { name: "Close" })[0])
    expect(onClose).toHaveBeenCalled()
  })

  describe("closed without saving", () => {
    function Form({ onClose }: { onClose: () => void }) {
      const [text, setText] = useState("stored")
      return (
        <WayDialog
          title="Way"
          form={{ text }}
          onSave={async () => {}}
          onClose={onClose}
        >
          <input
            aria-label="field"
            value={text}
            onChange={(event) => setText(event.target.value)}
          />
        </WayDialog>
      )
    }
    const field = () => screen.getByLabelText("field")
    const click = (name: string) =>
      fireEvent.click(screen.getByRole("button", { name }))
    const escape = () => fireEvent.keyDown(field(), { key: "Escape" })
    function showForm() {
      const onClose = vi.fn()
      showSection(agentPage(agentInfo()), <Form onClose={onClose} />)
      return onClose
    }

    it("closes at once while nothing was changed", () => {
      const onClose = showForm()
      fireEvent.change(field(), { target: { value: "typed" } })
      fireEvent.change(field(), { target: { value: "stored" } })
      escape()
      expect(onClose).toHaveBeenCalledTimes(1)
    })

    it("asks once something was, whichever way it is closed", async () => {
      const onClose = showForm()
      fireEvent.change(field(), { target: { value: "typed" } })
      escape()
      expect(screen.getByRole("alertdialog")).toBeInTheDocument()
      click("Stay")
      expect(screen.queryByRole("alertdialog")).toBeNull()
      expect(field()).toHaveValue("typed")
      expect(onClose).not.toHaveBeenCalled()

      click("Cancel")
      click("Discard changes")
      await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1))
    })
  })
})

describe("WaySecret", () => {
  it("keeps the stored key until another is typed, or it is removed", () => {
    const onChange = vi.fn()
    const page = agentPage(agentInfo())
    const secret = (value: string) => (
      <WaySecret label="Key" value={value} stored={KEY} onChange={onChange} />
    )
    const view = showSection(page, secret(KEY))
    const field = screen.getByLabelText("Key")
    expect(field).toHaveValue("")
    expect(field).toHaveAttribute("placeholder", expect.stringContaining(KEY))
    fireEvent.change(field, { target: { value: "sk-new" } })
    expect(onChange).toHaveBeenLastCalledWith("sk-new")
    fireEvent.click(
      screen.getByRole("button", { name: "Remove the saved key" })
    )
    expect(onChange).toHaveBeenLastCalledWith("")
    view.unmount()

    // What was typed taken out again: the stored one is back.
    showSection(page, secret("sk-new"))
    fireEvent.change(screen.getByLabelText("Key"), { target: { value: "" } })
    expect(onChange).toHaveBeenLastCalledWith(KEY)
  })
})

describe("Grok's own endpoint", () => {
  const SETTINGS: GrokSettings = {
    default_reasoning_effort: null,
    permission_mode: "auto",
    custom_model_id: "grok-4.7",
    custom_base_url: "https://gateway.example/v1",
    custom_api_key: KEY,
    custom_api_backend: "messages",
    custom_context_window: null,
    custom_reasoning_efforts: ["high"],
    custom_extra_models: ["extra-a"],
    auto_compact_threshold_percent: null,
  }
  const open = (more: Partial<GrokSettings> = {}) =>
    openWay({
      agent_type: "grok",
      name: "Grok",
      grok_settings: { ...SETTINGS, ...more },
    }).page

  it("leaves the levels and the other models as they are while untouched", async () => {
    const page = open()
    save()
    await stored()
    const params = configWritten(page)?.params
    expect(params?.grok_structured).toMatchObject({
      permissionMode: "auto",
      customModelId: "grok-4.7",
      customApiKey: KEY,
      customReasoningEfforts: null,
    })
    expect(params?.grok_structured).not.toHaveProperty("customExtraModels")
    expect(page.writeEnv).toHaveBeenCalledWith(
      "grok",
      { GROK_AUTH_MODE: "custom" },
      false
    )
  })

  it("lists the endpoint's models with the stored key, and sends what moved", async () => {
    const page = open()
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "Choose models…" }))
    await waitFor(() =>
      expect(listProviderModels).toHaveBeenCalledWith({
        protocol: "anthropic",
        baseUrl: "https://gateway.example/v1",
        keySource: { kind: "agentOwn", agentType: "grok", masked: KEY },
        keyHeader: null,
      })
    )
    const picker = await screen.findByRole("dialog", { name: "Choose models" })
    const row = (await within(picker).findByText("extra-b")).closest("label")!
    await user.click(within(row).getByRole("checkbox"))
    await user.click(
      within(picker).getByRole("button", { name: "Use 2 models" })
    )

    const levels = screen.getByRole("group", {
      name: "Reasoning effort levels",
    })
    await user.click(within(levels).getByRole("button", { name: "low" }))
    await user.click(screen.getByRole("button", { name: "Save" }))
    await stored()
    const params = configWritten(page)?.params
    expect(params?.grok_structured).toMatchObject({
      // In the order of the levels, not of the clicks: Grok starts on the
      // first when no default is set.
      customReasoningEfforts: ["low", "high"],
      customExtraModels: ["extra-a", "extra-b"],
    })
  })

  it("wants a model, and takes everything out again", async () => {
    const page = open()
    type("Model ID", " ")
    save()
    expect(screen.getByText("Enter a model ID.")).toBeInTheDocument()
    expect(page.writeConfig).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    await stored()
    const params = configWritten(page)?.params
    expect(params?.grok_structured).toMatchObject({
      permissionMode: "auto",
      customModelId: null,
      customApiKey: null,
    })
    expect(page.writeEnv).toHaveBeenCalledWith(
      "grok",
      { GROK_AUTH_MODE: null },
      false
    )
  })

  it("has nothing to take out before there is one", () => {
    open({ custom_model_id: null })
    expect(screen.queryByRole("button", { name: "Remove" })).toBeNull()
  })
})

describe("Hermes' own providers", () => {
  const open = (config: Record<string, unknown>) =>
    openWay({
      agent_type: "hermes",
      name: "Hermes",
      config_json: JSON.stringify({ setupCommand: "hermes setup", ...config }),
    })

  it("keeps the stored key, and sends one that was typed", async () => {
    const stays = open({ provider: "openrouter", apiKey: KEY, model: "m" })
    save()
    await stored()
    expect(acpUpdateHermesConfig).toHaveBeenCalledWith({
      provider: "openrouter",
      apiKey: null,
      model: "m",
      baseUrl: null,
    })
    stays.unmount()

    open({ provider: "openrouter", apiKey: KEY, model: "m" })
    type("API key", "sk-new")
    save()
    await stored()
    expect(acpUpdateHermesConfig).toHaveBeenLastCalledWith(
      expect.objectContaining({ apiKey: "sk-new" })
    )
  })

  it("lists the models of an endpoint of the user's own", async () => {
    open({
      provider: "custom",
      apiKey: KEY,
      baseUrl: "https://gateway.example/v1",
    })
    const user = userEvent.setup()
    await user.click(
      screen.getByRole("button", { name: "Choose from the provider's models" })
    )
    await waitFor(() =>
      expect(listProviderModels).toHaveBeenCalledWith({
        protocol: "openai",
        baseUrl: "https://gateway.example/v1",
        keySource: { kind: "agentOwn", agentType: "hermes", masked: KEY },
        keyHeader: null,
      })
    )
    await user.click(await screen.findByRole("option", { name: /extra-b/ }))
    expect(screen.getByLabelText("Model")).toHaveValue("extra-b")
  })

  it("shows its own setup, and leaves a provider it has no fields for alone", () => {
    open({ provider: "something-else" })
    expect(screen.getByText("hermes setup")).toBeInTheDocument()
    expect(screen.queryByLabelText("API key")).toBeNull()
    save()
    expect(
      screen.getByText(/This provider can’t be edited in fields/)
    ).toBeInTheDocument()
    expect(acpUpdateHermesConfig).not.toHaveBeenCalled()
  })
})

describe("Cline's own providers", () => {
  const open = (config: Record<string, unknown>) =>
    openWay({
      agent_type: "cline",
      name: "Cline",
      config_json: JSON.stringify(config),
    }).page
  const written = (page: AgentPage) =>
    JSON.parse(configWritten(page)?.params?.config_json ?? "null")

  it("changes the address and keeps the rest, the model table too", async () => {
    const page = open({
      apiProvider: "openai-compatible",
      apiKey: KEY,
      apiBaseUrl: "https://relay.test/v1",
      model: "glm-5.2",
      models: ["glm-5.2", "old"],
    })
    type(/^Address/, "https://other.test/v1")
    save()
    await stored()
    expect(written(page)).toEqual({
      apiProvider: "openai-compatible",
      apiKey: KEY,
      apiBaseUrl: "https://other.test/v1",
      model: "glm-5.2",
      models: ["glm-5.2", "old"],
    })
  })

  it("shows the command of a sign-in, and stores no key for one", async () => {
    const page = open({ apiProvider: "cline-pass", model: "m" })
    expect(screen.getByText("cline auth cline-pass")).toBeInTheDocument()
    expect(screen.queryByLabelText("API key")).toBeNull()
    save()
    await stored()
    expect(written(page)).toEqual({ apiProvider: "cline-pass", model: "m" })
  })

  it("keeps one that was set up outside Codeg", async () => {
    const page = open({ apiProvider: "bedrock", model: "m" })
    save()
    await stored()
    expect(written(page).apiProvider).toBe("bedrock")
  })
})

describe("the ways kept in variables", () => {
  it("wants a key for Antigravity, and takes both kinds out", async () => {
    const empty = openWay({ agent_type: "antigravity", name: "Antigravity" })
    expect(screen.queryByRole("button", { name: "Remove" })).toBeNull()
    save()
    expect(empty.page.writeEnv).not.toHaveBeenCalled()
    type(/^Gemini API key/i, "g-key")
    save()
    await stored()
    expect(empty.page.writeEnv).toHaveBeenCalledWith(
      "antigravity",
      expect.objectContaining({ GEMINI_API_KEY: "g-key" }),
      false
    )
    empty.unmount()

    const { page } = openWay({
      agent_type: "antigravity",
      name: "Antigravity",
      env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: KEY },
    })
    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    await stored()
    expect(page.writeEnv).toHaveBeenCalledWith(
      "antigravity",
      expect.objectContaining({ GEMINI_API_KEY: null, GOOGLE_API_KEY: null }),
      false
    )
  })

  it("stores OpenClaw's gateway, and sends an untouched token back as it came", async () => {
    const { page } = openWay({
      agent_type: "open_claw",
      name: "OpenClaw",
      env: { OPENCLAW_GATEWAY_URL: "wss://a", OPENCLAW_GATEWAY_TOKEN: KEY },
    })
    type(/^Gateway URL/, "wss://b")
    save()
    await stored()
    expect(page.writeEnv).toHaveBeenCalledWith(
      "open_claw",
      {
        OPENCLAW_GATEWAY_URL: "wss://b",
        OPENCLAW_GATEWAY_TOKEN: KEY,
        OPENCLAW_SESSION_KEY: null,
      },
      false
    )
  })

  it("stores what Vertex AI signs in with, and chooses it", async () => {
    const { page } = openWay({
      agent_type: "gemini",
      name: "Gemini CLI",
      env: { GOOGLE_API_KEY: KEY },
    })
    type(/GOOGLE_CLOUD_PROJECT/, "my-project")
    save()
    await stored()
    const change = configWritten(page)
    expect(change?.env).toMatchObject({ GOOGLE_CLOUD_PROJECT: "my-project" })
    expect(JSON.parse(change?.params?.config_json ?? "")).toEqual({
      env: { GOOGLE_CLOUD_PROJECT: "my-project" },
      security: { auth: { selectedType: "vertex-ai" } },
    })
    // Of a key that wasn't touched only the mask is known: it stays where it
    // is, and isn't written where it is not.
    expect(change?.env).not.toHaveProperty("GOOGLE_API_KEY")
  })

  it("sends a key for Vertex AI that was typed to both places", async () => {
    const { page } = openWay({
      agent_type: "gemini",
      name: "Gemini CLI",
      env: { GOOGLE_API_KEY: KEY },
    })
    type(/GOOGLE_API_KEY/, "sk-new")
    save()
    await stored()
    const change = configWritten(page)
    expect(change?.env).toMatchObject({ GOOGLE_API_KEY: "sk-new" })
    expect(JSON.parse(change?.params?.config_json ?? "")).toMatchObject({
      env: { GOOGLE_API_KEY: "sk-new" },
    })
  })

  it("doesn't write over a settings.json nobody can read", async () => {
    openWay({
      agent_type: "gemini",
      name: "Gemini CLI",
      env: { GOOGLE_CLOUD_PROJECT: "p" },
      config_json: '{ "theme": "dark", // mine',
    })
    type(/GOOGLE_CLOUD_PROJECT/, "q")
    save()
    expect(
      await screen.findByText(/^Native JSON config format error/)
    ).toBeInTheDocument()
    expect(screen.getByRole("dialog")).toBeInTheDocument()
  })
})
