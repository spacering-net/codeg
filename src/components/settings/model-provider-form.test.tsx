import { render, screen, waitFor, within } from "@testing-library/react"
import userEvent, { type UserEvent } from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const h = vi.hoisted(() => ({
  create: vi.fn(),
  update: vi.fn(),
  reveal: vi.fn(),
  test: vi.fn(),
  list: vi.fn(),
  throughRelay: vi.fn(),
  info: vi.fn(),
  warning: vi.fn(),
}))

vi.mock("@/lib/api/model-providers", () => ({
  createModelProvider: h.create,
  updateModelProvider: h.update,
  revealModelProviderKey: h.reveal,
  testModelProvider: h.test,
}))
vi.mock("@/lib/api", () => ({ listProviderModels: h.list }))
vi.mock("@/lib/relay/embedded", async (original) => ({
  ...(await original<typeof import("@/lib/relay/embedded")>()),
  isReachedThroughRelay: h.throughRelay,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [{ agent_type: "claude_code", enabled: true }],
    fresh: true,
  }),
}))
vi.mock("@/stores/sources-store", () => ({
  useSources: () => ({
    kinds: [
      { kind: "claude_code", add: { protocols: ["anthropic_messages"] } },
    ],
  }),
}))
vi.mock("sonner", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
    info: h.info,
    warning: h.warning,
  },
}))

import enMessages from "@/i18n/messages/en.json"
import { findPreset } from "@/lib/provider-presets"
import type { ModelProviderInfo } from "@/lib/types"

import { CUSTOM_PROVIDER } from "./model-provider-choice"
import {
  ModelProviderForm,
  endpointsOf,
  type ModelProviderFormProps,
} from "./model-provider-form"

const ANTHROPIC = {
  protocol: "anthropic_messages",
  baseUrl: "https://relay.example/claude",
} as const
const CHAT = {
  protocol: "openai_chat",
  baseUrl: "https://relay.example/v1",
} as const
const CLAUDE = {
  kind: "claude_code",
  protocols: ["anthropic_messages"],
} as const

function provider(over: Partial<ModelProviderInfo> = {}): ModelProviderInfo {
  return {
    id: 3,
    uid: "u3",
    name: "Relay",
    has_key: true,
    key_hint: "a1b2",
    no_key: false,
    billing: null,
    endpoints: [ANTHROPIC, CHAT],
    models: [{ id: "glm-5.2", contextWindow: 200_000 }],
    preset_id: null,
    sources: [],
    created_at: "",
    updated_at: "",
    ...over,
  }
}

/** One of a well-known service, with a key and a name of the user's. */
const madeFrom = (preset_id: string) =>
  provider({ preset_id, endpoints: findPreset(preset_id)?.endpoints })

function renderForm(props: Partial<ModelProviderFormProps> = {}) {
  const onSaved = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ModelProviderForm onSaved={onSaved} onCancel={vi.fn()} {...props} />
    </NextIntlClientProvider>
  )
  return { onSaved, user: userEvent.setup() }
}

const ADD_MODEL = enMessages.ProviderModels.list.addPlaceholder
const AGAIN = /changed the service or its address/
const keyField = () => screen.getByLabelText("API Key")
/** Opens the choice of what it is made from. */
const openChoice = async (user: UserEvent, name = "Provider") => {
  await user.click(screen.getByRole("combobox", { name }))
  return within(await screen.findByRole("listbox"))
}
const pick = async (user: UserEvent, name: string | RegExp) => {
  const choice = await openChoice(user)
  await user.click(choice.getByRole("option", { name }))
}
const save = (user: UserEvent) =>
  user.click(screen.getByRole("button", { name: "Save" }))
/** What the only edit sent. */
const sent = () => {
  expect(h.update).toHaveBeenCalledTimes(1)
  return h.update.mock.calls[0][0]
}

beforeEach(() => {
  vi.clearAllMocks()
  h.create.mockResolvedValue(provider({ id: 9 }))
  h.update.mockResolvedValue({
    provider: provider(),
    updatedInTerminal: [],
    terminalWarnings: [],
  })
  h.throughRelay.mockReturnValue(false)
})

describe("a new model provider", () => {
  it("asks what it is made from, and nothing else before that", async () => {
    const { user } = renderForm()
    expect(
      screen.getByRole("combobox", { name: "Provider" })
    ).toHaveTextContent("Choose one")
    expect(screen.queryByRole("textbox")).toBeNull()
    const buttons = () =>
      screen.getAllByRole("button").map((button) => button.textContent)
    expect(buttons()).toEqual(["Cancel"])

    const options = (await openChoice(user)).getAllByRole("option")
    expect(options[0]).toHaveTextContent("Anthropic")
    expect(options[options.length - 1]).toHaveTextContent("Custom")
    await user.click(options[options.length - 1])
    expect(screen.getByLabelText("Base URL")).toBeVisible()
    expect(screen.getByRole("combobox", { name: "Billing" })).toBeVisible()
    expect(buttons()).toEqual(expect.arrayContaining(["Test", "Save"]))
  })

  it("takes only a key for a well-known service", async () => {
    const { onSaved, user } = renderForm()
    const choice = await openChoice(user)
    await user.click(choice.getByRole("option", { name: "DeepSeek" }))
    expect(screen.getByLabelText("Name")).toHaveValue("DeepSeek")
    // The rest is right as it is.
    expect(screen.queryByLabelText("Base URL")).toBeNull()
    expect(screen.queryByRole("combobox", { name: "Billing" })).toBeNull()

    await user.type(keyField(), "sk-ds")
    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1))
    expect(onSaved.mock.calls[0][0]).toEqual(provider({ id: 9 }))
    // It is made for no agent, so nobody needs to know its models.
    expect(h.list).not.toHaveBeenCalled()
    expect(h.create).toHaveBeenCalledWith({
      name: "DeepSeek",
      apiKey: "sk-ds",
      endpoints: [
        {
          protocol: "anthropic_messages",
          baseUrl: "https://api.deepseek.com/anthropic",
        },
        { protocol: "openai_responses", baseUrl: "https://api.deepseek.com" },
        { protocol: "openai_chat", baseUrl: "https://api.deepseek.com/v1" },
      ],
      models: [],
      presetId: "deepseek",
      billing: null,
      noKey: false,
    })
  })

  it("says of a service on this computer where that is, and has no page for its keys", async () => {
    const { user } = renderForm({ start: "deepseek" })
    const page = () => screen.queryByRole("button", { name: "Get API key" })
    expect(page()).toBeVisible()
    const choice = await openChoice(user)
    await user.click(choice.getByRole("option", { name: /^Ollama/ }))
    expect(screen.getByLabelText("Name")).toHaveValue(
      "Ollama (where Codeg runs)"
    )
    expect(page()).toBeNull()

    // It takes none, unless the user set one up there.
    expect(keyField()).toBeDisabled()
    expect(
      screen.getByRole("checkbox", { name: "This service takes no key" })
    ).toBeChecked()
    await save(user)
    await waitFor(() => expect(h.create).toHaveBeenCalledTimes(1))
    expect(h.create.mock.calls[0][0]).toMatchObject({
      presetId: "ollama",
      apiKey: "",
      noKey: true,
    })
  })

  it("starts from a service's addresses when made one's own, with who can use each", async () => {
    const { user } = renderForm({ start: "deepseek" })
    const choice = await openChoice(user)
    await user.click(choice.getByRole("option", { name: "Custom" }))
    expect(
      screen.getByDisplayValue("https://api.deepseek.com/anthropic")
    ).toBeVisible()
    expect(screen.getByText("Usable by: Claude Code")).toBeVisible()
    const unused = screen.getAllByText("No agent uses this format yet.")
    expect(unused).toHaveLength(2)
  })

  it("says what is missing, one thing at a time", async () => {
    const { user } = renderForm({ start: CUSTOM_PROVIDER })
    await save(user)
    expect(await screen.findByText("Provider name is required.")).toBeVisible()
    await user.type(screen.getByLabelText("Name"), "Relay")
    await save(user)
    expect(await screen.findByText("API Key is required.")).toBeVisible()
    await user.type(keyField(), "sk")
    await save(user)
    expect(
      await screen.findByText(
        "At least one endpoint with a base URL is required."
      )
    ).toBeVisible()
    expect(h.create).not.toHaveBeenCalled()
  })

  it("offers only what the agent it is made for can talk", async () => {
    const { user } = renderForm({
      forAgent: { kind: "gemini", protocols: ["gemini"] },
    })
    const choice = await openChoice(user)
    const options = choice.getAllByRole("option")
    expect(options.map((option) => option.textContent)).toEqual([
      "Google Gemini",
      "Custom",
    ])
    await user.click(options[1])
    expect(
      screen.getByRole("combobox", { name: "Message format" })
    ).toHaveTextContent("Gemini")
    expect(screen.getByRole("button", { name: "Add endpoint" })).toBeDisabled()
  })

  it("offers the ones there are first, and leaves those to the caller", async () => {
    const onExisting = vi.fn()
    const { user } = renderForm({ existing: [provider()], onExisting })
    const choice = await openChoice(user)
    expect(choice.getByText("Already added")).toBeVisible()
    const [first] = choice.getAllByRole("option")
    expect(first).toHaveTextContent(/^Relay\s*relay\.example$/)
    await user.click(first)
    expect(onExisting).toHaveBeenCalledExactlyOnceWith(3)
    expect(screen.queryByLabelText("Name")).toBeNull()
  })

  it("fills in the model its agent runs on, once the key is there", async () => {
    h.list.mockResolvedValue({
      url: "",
      models: [{ id: "deepseek-v4.1" }, { id: "deepseek-v4" }],
    })
    const { onSaved, user } = renderForm({
      start: "deepseek",
      forAgent: CLAUDE,
    })
    await user.type(keyField(), "sk-ds")
    const model = screen.getByRole("textbox", { name: "Model" })
    await waitFor(() => expect(model).toHaveValue("deepseek-v4.1"))
    expect(h.list).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        baseUrl: "https://api.deepseek.com/anthropic",
        keySource: { kind: "inline", apiKey: "sk-ds" },
      })
    )
    // Without one the agent couldn't start.
    await user.clear(model)
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled()
    await user.type(model, "deepseek-v4")
    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1))
    expect(onSaved.mock.calls[0][1]).toEqual({
      model: "deepseek-v4",
      ids: ["deepseek-v4.1", "deepseek-v4"],
    })
    // Kept, for the agents it is used for later.
    expect(h.create.mock.calls[0][0]).toMatchObject({
      models: [{ id: "deepseek-v4" }],
    })
  })

  it("waits for the models that are being read rather than going without", async () => {
    let answer: (list: { models: { id: string }[] }) => void = () => {}
    h.list.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const { onSaved, user } = renderForm({
      start: "deepseek",
      forAgent: CLAUDE,
    })
    await user.type(keyField(), "sk-ds")
    await save(user)
    // Past the time the service would have been asked by itself.
    await new Promise((resolve) => setTimeout(resolve, 500))
    expect(h.list).toHaveBeenCalledTimes(1)
    answer({ models: [{ id: "deepseek-v4.1" }] })
    const model = screen.getByRole("textbox", { name: "Model" })
    await waitFor(() => expect(model).toHaveValue("deepseek-v4.1"))
    expect(h.create).not.toHaveBeenCalled()

    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1))
    expect(onSaved.mock.calls[0][1].model).toBe("deepseek-v4.1")
  })

  it("goes without a model only after saying that they can't be read", async () => {
    h.list.mockRejectedValue(new Error("no such page"))
    const { onSaved, user } = renderForm({
      start: "deepseek",
      forAgent: CLAUDE,
    })
    await user.type(keyField(), "sk-ds")
    await save(user)
    expect(await screen.findByText(/no such page/)).toBeVisible()
    expect(
      screen.getByText("Name a model, or go on without one.")
    ).toBeVisible()
    expect(h.create).not.toHaveBeenCalled()

    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1))
    expect(onSaved.mock.calls[0][1]).toEqual({ model: "", ids: [] })
    expect(h.list).toHaveBeenCalledTimes(1)
  })

  it("asks an address of the user's own only once it is complete", async () => {
    h.list.mockResolvedValue({ url: "", models: [{ id: "glm-5.2" }] })
    const { onSaved, user } = renderForm({
      start: CUSTOM_PROVIDER,
      forAgent: CLAUDE,
    })
    await user.type(screen.getByLabelText("Name"), "Relay")
    await user.type(keyField(), "sk-relay")
    await user.type(screen.getByLabelText("Base URL"), ANTHROPIC.baseUrl)
    // Longer than a known service is waited for.
    await new Promise((resolve) => setTimeout(resolve, 500))
    expect(h.list).not.toHaveBeenCalled()

    // The model nobody has seen yet is shown first.
    await save(user)
    const model = screen.getByRole("textbox", { name: "Model" })
    await waitFor(() => expect(model).toHaveValue("glm-5.2"))
    expect(model).toHaveFocus()
    expect(screen.getByText(/own models aren't offered here/)).toBeVisible()
    expect(h.create).not.toHaveBeenCalled()

    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1))
    expect(onSaved.mock.calls[0][1]).toEqual({
      model: "glm-5.2",
      ids: ["glm-5.2"],
    })
  })

  it("needs no key for a service that takes none", async () => {
    h.test.mockResolvedValue({ ok: true })
    const { user } = renderForm({ start: CUSTOM_PROVIDER })
    await user.type(screen.getByLabelText("Name"), "Local")
    await user.type(screen.getByLabelText("Base URL"), "http://127.0.0.1:8080")
    await user.click(
      screen.getByRole("checkbox", { name: "This service takes no key" })
    )
    expect(keyField()).toBeDisabled()

    await user.click(screen.getByRole("button", { name: "Test" }))
    expect(await screen.findByText("It works.")).toBeVisible()
    const endpoint = {
      protocol: "anthropic_messages",
      baseUrl: "http://127.0.0.1:8080",
    }
    expect(h.test).toHaveBeenCalledWith({ endpoint })

    await save(user)
    await waitFor(() => expect(h.create).toHaveBeenCalledTimes(1))
    expect(h.create.mock.calls[0][0]).toMatchObject({
      apiKey: "",
      noKey: true,
      endpoints: [endpoint],
    })
  })

  it("is made once, whatever fails after that", async () => {
    // As the backend answers it: what was sent, with an id.
    h.create.mockImplementation(async (input) =>
      provider({
        id: 9,
        name: input.name,
        endpoints: input.endpoints,
        models: input.models,
        preset_id: input.presetId,
      })
    )
    const onSaved = vi
      .fn()
      .mockRejectedValueOnce(new Error("Codex is busy"))
      .mockRejectedValueOnce(new Error("Codex is busy again"))
      .mockResolvedValue(undefined)
    const { user } = renderForm({ start: "deepseek", onSaved })
    await user.type(keyField(), "sk-ds")
    await save(user)
    expect(await screen.findByText("Codex is busy")).toBeVisible()
    // Another choice would turn it into another service's.
    expect(screen.getByRole("combobox", { name: "Provider" })).toBeDisabled()
    // Nothing changed since: nothing to store.
    await save(user)
    expect(await screen.findByText("Codex is busy again")).toBeVisible()
    expect(h.update).not.toHaveBeenCalled()

    await user.type(screen.getByLabelText("Name"), " 2")
    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(3))
    expect(h.create).toHaveBeenCalledTimes(1)
    expect(sent()).toStrictEqual({ id: 9, name: "DeepSeek 2" })
  })
})

describe("a typed key", () => {
  it("isn't taken along to another service", async () => {
    h.list.mockResolvedValue({ url: "", models: [{ id: "claude-opus-5" }] })
    const { user } = renderForm({ start: "deepseek", forAgent: CLAUDE })
    await user.type(keyField(), "sk-ds")
    const choice = await openChoice(user)
    await user.click(choice.getByRole("option", { name: "Anthropic" }))
    expect(keyField()).toHaveValue("")
    expect(screen.getByText(AGAIN)).toBeVisible()
    // Longer than a known service is waited for.
    await new Promise((resolve) => setTimeout(resolve, 500))
    const asked = () => h.list.mock.calls.map(([{ baseUrl }]) => baseUrl)
    expect(asked()).not.toContain("https://api.anthropic.com")
    await save(user)
    expect(await screen.findByText("API Key is required.")).toBeVisible()

    await user.type(keyField(), "sk-ant")
    expect(screen.queryByText(AGAIN)).toBeNull()
    await waitFor(() =>
      expect(h.list).toHaveBeenLastCalledWith(
        expect.objectContaining({
          baseUrl: "https://api.anthropic.com",
          keySource: { kind: "inline", apiKey: "sk-ant" },
        })
      )
    )
  })

  it("isn't taken along when a service is made one's own", async () => {
    const { user } = renderForm({ start: "deepseek" })
    await user.type(keyField(), "sk-ds")
    const choice = await openChoice(user)
    await user.click(choice.getByRole("option", { name: "Custom" }))
    expect(keyField()).toHaveValue("")
  })

  it("is for the host it was entered with, whichever came first", async () => {
    const { user } = renderForm({ start: CUSTOM_PROVIDER })
    await user.type(keyField(), "sk-a")
    const address = screen.getByLabelText("Base URL")
    await user.type(address, "https://a.example")
    await user.tab()
    await user.type(address, "/v1")
    expect(keyField()).toHaveValue("sk-a")

    await user.clear(address)
    await user.type(address, "https://b.example")
    expect(keyField()).toHaveValue("")
    expect(screen.getByText(AGAIN)).toBeVisible()
    expect(screen.getByRole("button", { name: "Test" })).toBeDisabled()
  })

  it("isn't replaced by the stored one when the address changes after it", async () => {
    const { user } = renderForm({ provider: provider() })
    await user.type(keyField(), "sk-new")
    const [address] = screen.getAllByLabelText("Base URL")
    await user.clear(address)
    await user.type(address, "https://other.example")
    await save(user)
    expect(await screen.findByText("API Key is required.")).toBeVisible()
    expect(h.update).not.toHaveBeenCalled()
  })
})

describe("an edit", () => {
  it("sends only what was changed", async () => {
    const { user } = renderForm({ provider: provider() })
    await user.type(screen.getByLabelText("Name"), " 2")
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({ id: 3, name: "Relay 2" })
  })

  it("is saved as it is too, for a key that was refused", async () => {
    const { onSaved, user } = renderForm({ provider: provider() })
    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1))
    expect(sent()).toStrictEqual({ id: 3 })
  })

  it("is saved with Enter", async () => {
    const { onSaved, user } = renderForm({ provider: provider() })
    await user.type(keyField(), "sk-new{Enter}")
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1))
    expect(sent()).toHaveProperty("apiKey", "sk-new")
  })

  it("adds a model with Enter, without saving", async () => {
    const { user } = renderForm({ provider: provider() })
    await user.type(
      screen.getByRole("textbox", { name: ADD_MODEL }),
      "glm-6{Enter}"
    )
    expect(screen.getByRole("button", { name: /glm-6/ })).toBeInTheDocument()
    expect(h.update).not.toHaveBeenCalled()
  })

  it("keeps how it charges only where that isn't what the template says", async () => {
    const { user } = renderForm({
      provider: provider({ preset_id: "deepseek" }),
    })
    const billing = screen.getByRole("combobox", { name: "Billing" })
    expect(billing).toHaveTextContent("Pay as you go")
    await user.click(billing)
    await user.click(await screen.findByRole("option", { name: "Plan" }))
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({ id: 3, billing: "plan" })
  })

  it("says that no key is needed only when that was switched", async () => {
    const noKey = provider({ has_key: false, key_hint: null, no_key: true })
    const { user } = renderForm({ provider: noKey })
    await user.click(
      screen.getByRole("checkbox", { name: "This service takes no key" })
    )
    await user.type(keyField(), "sk-new")
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({
      id: 3,
      noKey: false,
      apiKey: "sk-new",
      endpoints: [ANTHROPIC, CHAT],
    })
  })

  it("sends an address, and what clears a template", async () => {
    const { user } = renderForm({
      provider: provider({ preset_id: "deepseek", billing: "plan" }),
    })
    const choice = await openChoice(user)
    await user.click(choice.getByRole("option", { name: "Custom" }))
    await user.type(screen.getAllByLabelText("Base URL")[0], "/v2")
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({
      id: 3,
      endpoints: [{ ...ANTHROPIC, baseUrl: `${ANTHROPIC.baseUrl}/v2` }, CHAT],
      presetId: "",
    })
  })
})

describe("the stored key", () => {
  it("is kept while the field is empty", async () => {
    const { user } = renderForm({ provider: provider() })
    expect(keyField()).toHaveValue("")
    expect(keyField()).toHaveAttribute("placeholder", "…a1b2")
    await user.type(screen.getByLabelText("Name"), " 2")
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).not.toHaveProperty("apiKey")
    expect(h.reveal).not.toHaveBeenCalled()
  })

  it("is replaced by a typed one, sent with the addresses it is for", async () => {
    const { user } = renderForm({ provider: provider() })
    await user.type(keyField(), " sk-new ")
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({
      id: 3,
      apiKey: "sk-new",
      endpoints: [ANTHROPIC, CHAT],
    })
  })

  it("is read once when shown, and isn't a new one then", async () => {
    h.reveal.mockResolvedValue("sk-stored")
    const { onSaved, user } = renderForm({ provider: provider() })
    await user.click(screen.getByRole("button", { name: "Show API key" }))
    await waitFor(() => expect(keyField()).toHaveValue("sk-stored"))
    expect(keyField()).toHaveAttribute("type", "text")
    await user.click(screen.getByRole("button", { name: "Hide API key" }))
    expect(keyField()).toHaveAttribute("type", "password")
    await user.click(screen.getByRole("button", { name: "Show API key" }))
    expect(h.reveal).toHaveBeenCalledTimes(1)
    expect(h.reveal).toHaveBeenCalledWith(3)
    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalled())
    expect(sent()).toStrictEqual({ id: 3 })
  })

  it("isn't another service's, at the same address either", async () => {
    h.reveal.mockResolvedValue("sk-stored")
    const { user } = renderForm({ provider: madeFrom("zai") })
    await user.click(screen.getByRole("button", { name: "Show API key" }))
    await waitFor(() => expect(keyField()).toHaveValue("sk-stored"))

    await pick(user, /^Z\.ai GLM Coding Plan/)
    expect(keyField()).toHaveValue("")
    expect(keyField()).not.toHaveAttribute("placeholder", "…a1b2")
    expect(screen.getByText(AGAIN)).toBeVisible()
    expect(screen.getByRole("button", { name: "Test" })).toBeDisabled()
    await save(user)
    expect(await screen.findByText("API Key is required.")).toBeVisible()
    expect(h.update).not.toHaveBeenCalled()

    // Unless the user says so.
    await user.type(keyField(), "sk-stored")
    expect(screen.queryByText(AGAIN)).toBeNull()
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({
      id: 3,
      presetId: "zai-coding-plan",
      apiKey: "sk-stored",
      endpoints: findPreset("zai-coding-plan")?.endpoints,
    })
  })

  it("is there again when going back to its service", async () => {
    const { user } = renderForm({ provider: madeFrom("zai") })
    await pick(user, /^Z\.ai GLM Coding Plan/)
    expect(screen.getByText(AGAIN)).toBeVisible()
    await user.type(keyField(), "sk-plan")
    await pick(user, /^Z\.ai \(/)
    expect(keyField()).toHaveValue("")
    expect(keyField()).toHaveAttribute("placeholder", "…a1b2")
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({ id: 3 })
  })

  it("comes back only with the addresses it was stored with", async () => {
    const gateway = {
      protocol: "openai_responses",
      baseUrl: "https://gateway.example/v1",
    } as const
    const { user } = renderForm({
      provider: provider({ preset_id: "openai", endpoints: [gateway] }),
    })
    await pick(user, "Anthropic")
    await user.type(keyField(), "sk-ant")
    await pick(user, "OpenAI")
    expect(keyField()).toHaveAttribute("placeholder", "…a1b2")
    expect(screen.getByLabelText("Base URL")).toHaveValue(gateway.baseUrl)
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({ id: 3 })
  })

  it("isn't for another service's addresses made one's own", async () => {
    const { user } = renderForm({ provider: madeFrom("zai") })
    await pick(user, "Anthropic")
    await pick(user, "Custom")
    expect(keyField()).not.toHaveAttribute("placeholder", "…a1b2")
    await save(user)
    expect(await screen.findByText("API Key is required.")).toBeVisible()
    expect(h.update).not.toHaveBeenCalled()
  })

  it("is there again with the addresses of the user's own", async () => {
    const { user } = renderForm({ provider: provider() })
    await pick(user, /^Ollama/)
    await pick(user, "Custom")
    expect(screen.getByDisplayValue(CHAT.baseUrl)).toBeVisible()
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({ id: 3 })
  })

  it("stays after a look at a service that takes none", async () => {
    const { user } = renderForm({ provider: madeFrom("lmstudio") })
    await pick(user, /^Ollama/)
    expect(keyField()).toBeDisabled()
    await pick(user, /^LM Studio/)
    expect(keyField()).toBeEnabled()
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalled())
    expect(sent()).toStrictEqual({ id: 3 })
  })

  it("stays too once it was added to a service that had none", async () => {
    const withKey = madeFrom("lmstudio")
    h.update.mockResolvedValue({
      provider: withKey,
      updatedInTerminal: [],
      terminalWarnings: [],
    })
    const { user } = renderForm({
      provider: { ...withKey, has_key: false, key_hint: null, no_key: true },
      // The form stays open, on what is stored by then.
      onSaved: vi.fn().mockRejectedValueOnce(new Error("Codex is busy")),
    })
    await user.click(
      screen.getByRole("checkbox", { name: "This service takes no key" })
    )
    await user.type(keyField(), "sk-lm")
    await save(user)
    expect(await screen.findByText("Codex is busy")).toBeVisible()
    expect(sent()).toStrictEqual({
      id: 3,
      noKey: false,
      apiKey: "sk-lm",
      endpoints: withKey.endpoints,
    })

    await pick(user, /^Ollama/)
    await pick(user, /^LM Studio/)
    await save(user)
    await waitFor(() => expect(h.update).toHaveBeenCalledTimes(2))
    expect(h.update.mock.calls[1][0]).toStrictEqual({ id: 3 })
  })

  it("can't be shown through a relay; what is typed can", async () => {
    h.throughRelay.mockReturnValue(true)
    const { user } = renderForm({ provider: provider() })
    expect(screen.queryByRole("button", { name: "Show API key" })).toBeNull()
    await user.type(keyField(), "sk-new")
    await user.click(screen.getByRole("button", { name: "Show API key" }))
    expect(keyField()).toHaveAttribute("type", "text")
    expect(h.reveal).not.toHaveBeenCalled()
  })

  it("says so when a terminal used it and has the new one now", async () => {
    h.update.mockResolvedValue({
      provider: provider(),
      updatedInTerminal: ["codex"],
      terminalWarnings: [],
    })
    const { user } = renderForm({ provider: provider() })
    await user.type(keyField(), "sk-new")
    await save(user)
    await waitFor(() =>
      expect(h.info).toHaveBeenCalledWith(
        "The terminal used the old address and key too: Codex. It has the new ones now."
      )
    )
    expect(h.warning).not.toHaveBeenCalled()
  })

  it("says what of the terminal couldn't be changed, and is saved all the same", async () => {
    const warning = "/home/me/.codex/config.toml can't be written"
    h.update.mockResolvedValue({
      provider: provider(),
      updatedInTerminal: [],
      terminalWarnings: [warning],
    })
    const { onSaved, user } = renderForm({ provider: provider() })
    await user.type(keyField(), "sk-new")
    await save(user)
    await waitFor(() => expect(onSaved).toHaveBeenCalled())
    expect(h.warning).toHaveBeenCalledWith(warning)
    expect(h.info).not.toHaveBeenCalled()
  })
})

describe("testing a model provider", () => {
  it("answers for each address, a failure in the page's words", async () => {
    h.test.mockImplementation(async ({ endpoint }) =>
      endpoint.protocol === "anthropic_messages"
        ? { ok: true, code: null, message: null }
        : {
            ok: false,
            code: "unauthorized",
            params: { status: "401" },
            message: "HTTP 401",
          }
    )
    const { user } = renderForm({ provider: provider() })
    await user.click(screen.getByRole("button", { name: "Test" }))
    expect(await screen.findByText("Anthropic Messages: works")).toBeVisible()
    expect(
      screen.getByText(
        "OpenAI Chat Completions: The key is invalid or has no permission (HTTP 401)."
      )
    ).toBeVisible()
    expect(h.test.mock.calls.map(([test]) => test)).toEqual([
      { id: 3, endpoint: ANTHROPIC },
      { id: 3, endpoint: CHAT },
    ])
  })

  it("shows the service's own words for a failure it has none for", async () => {
    h.test.mockResolvedValue({ ok: false, code: "later", message: "Teapot" })
    const { user } = renderForm({ provider: provider({ endpoints: [CHAT] }) })
    await user.click(screen.getByRole("button", { name: "Test" }))
    expect(
      await screen.findByText("OpenAI Chat Completions: Teapot")
    ).toBeVisible()
  })

  it("tests a typed key instead of the stored one, and forgets the answer on an edit", async () => {
    h.test.mockResolvedValue({ ok: true })
    const { user } = renderForm({ provider: provider({ endpoints: [CHAT] }) })
    await user.type(keyField(), "sk-new")
    await user.click(screen.getByRole("button", { name: "Test" }))
    expect(await screen.findByText("It works.")).toBeVisible()
    expect(h.test).toHaveBeenCalledWith({ endpoint: CHAT, apiKey: "sk-new" })
    await user.type(keyField(), "2")
    expect(screen.queryByText("It works.")).toBeNull()
  })
})

describe("a format in use", () => {
  const IN_USE =
    "In use by Claude Code: this format can't be removed or changed to another one. The address can."

  it("can move to another address, not go", () => {
    renderForm({
      provider: provider({
        sources: [
          {
            instance: "claude_code@relay",
            name: "",
            protocol: "anthropic_messages",
          },
        ],
      }),
    })
    expect(screen.getByText(IN_USE)).toBeVisible()
    const [used, free] = screen.getAllByRole("combobox", {
      name: "Message format",
    })
    expect(used).toBeDisabled()
    expect(free).toBeEnabled()
    const [removeUsed, removeFree] = screen.getAllByRole("button", {
      name: "Remove endpoint",
    })
    expect(removeUsed).toBeDisabled()
    expect(removeFree).toBeEnabled()
    expect(screen.getAllByLabelText("Base URL")[0]).toBeEnabled()
  })

  it("is named when the backend refuses to drop it", async () => {
    h.update.mockRejectedValue(
      new Error("PROVIDER_ENDPOINT_IN_USE:Claude Code")
    )
    const { onSaved, user } = renderForm({ provider: provider() })
    await user.click(
      screen.getAllByRole("button", { name: "Remove endpoint" })[0]
    )
    await save(user)
    expect(await screen.findByText(IN_USE)).toBeVisible()
    expect(onSaved).not.toHaveBeenCalled()
  })
})

describe("an address the backend refuses", () => {
  it("is explained in the page's language", async () => {
    h.update.mockRejectedValue({
      code: "invalid_input",
      message: "API URL must start with http:// or https://",
      i18n_key: "ModelProviderSettings.errors.addressScheme",
    })
    const { onSaved, user } = renderForm({ provider: provider() })
    await save(user)
    expect(
      await screen.findByText(
        enMessages.ModelProviderSettings.errors.addressScheme
      )
    ).toBeVisible()
    expect(onSaved).not.toHaveBeenCalled()
  })
})

describe("endpointsOf", () => {
  it("trims the addresses and leaves the empty ones out", () => {
    expect(
      endpointsOf([
        { protocol: "openai_chat", baseUrl: " https://a.example/v1 " },
        { protocol: "gemini", baseUrl: "  " },
      ])
    ).toEqual([{ protocol: "openai_chat", baseUrl: "https://a.example/v1" }])
  })
})
