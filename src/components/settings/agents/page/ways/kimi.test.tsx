import { fireEvent, screen, waitFor, within } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import { acpUpdateKimiCodeConfig, listProviderModels } from "@/lib/api"

import { KIMI_DEFAULT_MAX_CONTEXT } from "../kimi"
import { agentInfo, agentPage, showSection } from "../test-fixtures"
import { KimiWay } from "./kimi"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  acpUpdateKimiCodeConfig: vi.fn(),
  listProviderModels: vi.fn(),
}))

const kimi = enMessages.AcpAgentSettings.kimiCode
const KEY = "••••a1b2"
const STORED = {
  hasManagedBlock: true,
  interfaceType: "kimi",
  key: KEY,
  modelId: "m",
  maxContextSize: 262144,
}

function open(config: object | null, env: Record<string, string> = {}) {
  const onClose = vi.fn()
  const agent = agentInfo({
    agent_type: "kimi_code",
    name: "Kimi",
    env,
    config_json: config && JSON.stringify(config),
  })
  const view = showSection(agentPage(agent), <KimiWay onClose={onClose} />)
  return { ...view, onClose }
}

const field = (label: string) => screen.getByLabelText(label)
const type = (label: string, value: string) =>
  fireEvent.change(field(label), { target: { value } })
const save = () => fireEvent.click(screen.getByRole("button", { name: "Save" }))
const list = () =>
  fireEvent.click(
    screen.getByRole("button", { name: enMessages.ProviderModels.choose })
  )

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(acpUpdateKimiCodeConfig).mockResolvedValue(0)
  vi.mocked(listProviderModels).mockResolvedValue({
    url: "https://api.moonshot.ai/v1/models",
    models: [{ id: "kimi-k2.7-code" }],
  })
})

describe("KimiWay", () => {
  it("starts with the context window Kimi needs, and says what is missing", () => {
    const { onClose } = open(null)
    expect(field(kimi.maxContextLabel)).toHaveValue(
      String(KIMI_DEFAULT_MAX_CONTEXT)
    )
    save()
    expect(screen.getByText(kimi.errorApiKeyRequired)).toBeInTheDocument()
    expect(acpUpdateKimiCodeConfig).not.toHaveBeenCalled()
    expect(onClose).not.toHaveBeenCalled()
    // Nothing was stored that could be taken out.
    expect(screen.queryByRole("button", { name: "Remove" })).toBeNull()
  })

  it("stores the form, without levels while reasoning is off", async () => {
    const { onClose } = open(null)
    type("API key", "sk-abc")
    type(kimi.modelLabel, "kimi-k2.7-code")
    expect(screen.queryByRole("button", { name: "high" })).toBeNull()
    save()
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(acpUpdateKimiCodeConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        mode: "apikey",
        interfaceType: "kimi",
        apiKey: "sk-abc",
        model: "kimi-k2.7-code",
        maxContextSize: KIMI_DEFAULT_MAX_CONTEXT,
        reasoningEnabled: false,
        supportEfforts: [],
      })
    )
  })

  it("follows a known model's window, but never over one typed by hand", () => {
    const first = open(null)
    type(kimi.modelLabel, "k3")
    expect(field(kimi.maxContextLabel)).toHaveValue("1048576")
    first.unmount()

    open(null)
    type(kimi.maxContextLabel, "8192")
    type(kimi.modelLabel, "k3")
    expect(field(kimi.maxContextLabel)).toHaveValue("8192")
  })

  it("asks each interface's list with its own address and the stored key", async () => {
    for (const [interfaceType, protocol, baseUrl] of [
      ["kimi", "openai", "https://api.moonshot.ai/v1"],
      // A blank address is the SDK's own.
      ["anthropic", "anthropic", "https://api.anthropic.com"],
      ["google-genai", "gemini", "https://generativelanguage.googleapis.com"],
    ]) {
      vi.mocked(listProviderModels).mockClear()
      const view = open({ ...STORED, interfaceType })
      list()
      await waitFor(() =>
        expect(listProviderModels).toHaveBeenCalledWith({
          protocol,
          baseUrl,
          keySource: { kind: "agentOwn", agentType: "kimi_code", masked: KEY },
          keyHeader: null,
        })
      )
      view.unmount()
    }
  })

  it("says whether the key works, until another is typed", async () => {
    open({ ...STORED, modelId: "kimi-k2.7-code" })
    list()
    expect(await screen.findByText(/^Key works/)).toBeInTheDocument()
    type("API key", "sk-different")
    expect(screen.queryByText(/^Key works/)).toBeNull()
  })

  it("warns of a model the key doesn't reach", async () => {
    open(STORED)
    list()
    expect(await screen.findByText(kimi.modelNotInList)).toBeInTheDocument()
  })

  it("says in the user's language why the key failed", async () => {
    vi.mocked(listProviderModels).mockRejectedValue({
      code: "authentication_failed",
      message: "the key was rejected (HTTP 401)",
      i18n_key: "providerModels.unauthorized",
      i18n_params: { status: "401" },
    })
    open(STORED)
    list()
    expect(
      await screen.findByText(
        new RegExp(`^${kimi.fetchModelsFailed}: .*\\(HTTP 401\\)`)
      )
    ).toBeInTheDocument()
  })

  it("takes the window of a listed model with it", async () => {
    vi.mocked(listProviderModels).mockResolvedValue({
      url: "https://x/models",
      models: [{ id: "kimi-k3-long", contextWindow: 524288 }],
    })
    open(STORED)
    list()
    const option = await screen.findByRole("option", { name: /kimi-k3-long/ })
    fireEvent.click(within(option).getByText("kimi-k3-long"))
    expect(field(kimi.modelLabel)).toHaveValue("kimi-k3-long")
    expect(field(kimi.maxContextLabel)).toHaveValue("524288")
  })

  it("offers levels once reasoning is on, any other one too", async () => {
    const { onClose } = open(STORED)
    fireEvent.click(screen.getByRole("switch", { name: kimi.reasoningTitle }))
    fireEvent.click(screen.getByRole("button", { name: "high" }))
    fireEvent.click(screen.getByRole("button", { name: "low" }))
    const other = field(kimi.effortsCustomPlaceholder)
    fireEvent.change(other, { target: { value: " ultra " } })
    // Enter adds the level; it doesn't store the form.
    fireEvent.keyDown(other, { key: "Enter" })
    expect(other).toHaveValue("")
    expect(acpUpdateKimiCodeConfig).not.toHaveBeenCalled()

    save()
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    const [sent] = vi.mocked(acpUpdateKimiCodeConfig).mock.calls[0]
    expect(sent.reasoningEnabled).toBe(true)
    expect([...(sent.supportEfforts ?? [])].sort()).toEqual([
      "high",
      "low",
      "ultra",
    ])
  })

  it("drops a default level with its own chip", async () => {
    const { onClose } = open({
      ...STORED,
      capabilities: ["thinking"],
      supportEfforts: ["low", "high"],
      defaultEffort: "high",
    })
    fireEvent.click(screen.getByRole("button", { name: "high" }))
    save()
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    const [sent] = vi.mocked(acpUpdateKimiCodeConfig).mock.calls[0]
    expect(sent.supportEfforts).toEqual(["low"])
    expect(sent.defaultEffort || null).toBeNull()
  })

  it("names the variables that win over what is stored", () => {
    open(STORED, { KIMI_MODEL_NAME: "m" })
    expect(screen.getByText(/^KIMI_MODEL_NAME is set/)).toBeInTheDocument()
  })

  it("takes its block out again", async () => {
    const { onClose } = open(STORED)
    fireEvent.click(screen.getByRole("button", { name: "Remove" }))
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(acpUpdateKimiCodeConfig).toHaveBeenCalledWith({ mode: "login" })
  })
})
