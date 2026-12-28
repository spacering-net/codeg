import { act, fireEvent, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { beforeEach, describe, expect, it, vi } from "vitest"

import {
  acpUpdatePiConfig,
  listPiModelCapabilities,
  listProviderModels,
  loadPiConfig,
  type PiModelCatalog,
} from "@/lib/api"

import type { PiConfig } from "../pi"
import { agentInfo, agentPage, showSection } from "../test-fixtures"
import { PiWay } from "./pi"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  acpUpdatePiConfig: vi.fn(),
  listPiModelCapabilities: vi.fn(),
  listProviderModels: vi.fn(),
  loadPiConfig: vi.fn(),
}))

const CATALOG: PiModelCatalog = {
  status: "ok",
  models: [
    {
      provider: "openai",
      id: "gpt-5.6-sol",
      reasoning: true,
      thinkingLevelMap: { minimal: null, xhigh: "xhigh", max: "max" },
    },
    {
      provider: "openai",
      id: "gpt-4",
      reasoning: false,
      thinkingLevelMap: {},
    },
    {
      // Pi's own shape for a model whose thinking can't be switched off.
      provider: "openai",
      id: "always-thinks",
      reasoning: true,
      thinkingLevelMap: { off: null },
    },
  ],
}

const builtIn = (model = "gpt-5.6-sol", level = "max"): PiConfig => ({
  defaultProvider: "openai",
  defaultModel: model,
  defaultThinkingLevel: level,
  authProviders: ["openai"],
  customProviders: [],
})

const own = (level = ""): PiConfig => ({
  defaultProvider: "my-proxy",
  defaultModel: "local-model",
  defaultThinkingLevel: level,
  authProviders: ["my-proxy"],
  customProviders: [
    {
      id: "my-proxy",
      baseUrl: "https://proxy.example/v1",
      api: "anthropic-messages",
      models: [
        {
          id: "local-model",
          reasoning: true,
          thinkingLevelMap: { minimal: null, xhigh: null, max: null },
        },
        { id: "old", reasoning: null, thinkingLevelMap: {} },
      ],
    },
  ],
})

async function open(config: PiConfig, env: Record<string, string> = {}) {
  vi.mocked(loadPiConfig).mockResolvedValue(config)
  const onClose = vi.fn()
  const agent = agentInfo({ agent_type: "pi", name: "Pi", env })
  showSection(agentPage(agent), <PiWay onClose={onClose} />)
  await screen.findByLabelText("Model")
  return { onClose }
}

const save = () => fireEvent.click(screen.getByRole("button", { name: "Save" }))

beforeEach(() => {
  vi.clearAllMocks()
  vi.spyOn(console, "error").mockImplementation(() => {})
  vi.mocked(acpUpdatePiConfig).mockResolvedValue(undefined)
  vi.mocked(listPiModelCapabilities).mockResolvedValue(CATALOG)
})

describe("one of Pi's own providers", () => {
  it("stores the level a model lacks, and says what Pi runs it at", async () => {
    const { onClose } = await open(builtIn("gpt-4", "high"))
    expect(
      await screen.findByText(
        "gpt-4 doesn't offer High, so Pi runs it at Off. Models that offer High still get it."
      )
    ).toBeInTheDocument()
    fireEvent.change(screen.getByLabelText("API key"), {
      target: { value: "new-api-key" },
    })
    save()
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(acpUpdatePiConfig).toHaveBeenCalledWith({
      provider: "openai",
      model: "gpt-4",
      thinkingLevel: "high",
      apiKey: "new-api-key",
    })
  })

  it.each([
    [
      "always-thinks",
      "off",
      "always-thinks doesn't offer Off, so Pi runs it at Minimal. Models that offer Off still get it.",
    ],
    [
      "gpt-5.6-sol",
      "max",
      "gpt-5.6-sol offers: Off · Low · Medium · High · Extra high · Max.",
    ],
    ["gpt-9-unknown", "high", /^Pi doesn't list this model for this provider/],
  ])("says what Pi offers for %s", async (model, level, text) => {
    await open(builtIn(model, level))
    expect(await screen.findByText(text)).toBeInTheDocument()
  })

  it("says so when Pi could not be asked", async () => {
    vi.mocked(listPiModelCapabilities).mockResolvedValue({
      status: "timed_out",
      models: [],
    })
    await open(builtIn())
    expect(
      await screen.findByText(
        "Couldn't ask Pi which thinking levels this model offers."
      )
    ).toBeInTheDocument()
    expect(screen.queryByText(/^Pi doesn't list/)).toBeNull()
  })

  it("follows the model being typed, whenever Pi's answer arrives", async () => {
    let answer!: (catalog: PiModelCatalog) => void
    vi.mocked(listPiModelCapabilities).mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    await open(builtIn())
    fireEvent.change(screen.getByLabelText("Model"), {
      target: { value: "gpt-4" },
    })
    await act(async () => answer(CATALOG))
    expect(screen.getByText(/^gpt-4 doesn't offer Max/)).toBeInTheDocument()
  })
})

describe("a provider of the user's own", () => {
  it("lists its models with the key Pi keeps, and stores the whole list", async () => {
    vi.mocked(listProviderModels).mockResolvedValue({
      url: "https://proxy.example/v1/models",
      models: [{ id: "local-model" }, { id: "new-model" }],
    })
    const { onClose } = await open(own())
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "Choose models…" }))
    await waitFor(() =>
      expect(listProviderModels).toHaveBeenCalledWith({
        protocol: "anthropic",
        baseUrl: "https://proxy.example/v1",
        keySource: { kind: "piAuth", provider: "my-proxy" },
        keyHeader: null,
      })
    )
    const picker = await screen.findByRole("dialog", { name: "Choose models" })
    for (const id of ["new-model", "old"]) {
      const row = (await within(picker).findByText(id)).closest("label")!
      await user.click(within(row).getByRole("checkbox"))
    }
    await user.click(
      within(picker).getByRole("button", { name: "Use 2 models" })
    )
    save()
    await waitFor(() => expect(onClose).toHaveBeenCalled())
    expect(acpUpdatePiConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        provider: "my-proxy",
        model: "local-model",
        customModels: ["local-model", "new-model"],
      })
    )
  })

  it("refuses a level its model doesn't declare", async () => {
    const { onClose } = await open(own("max"))
    save()
    expect(
      screen.getByText(
        "This level isn't in the available list above — pi would clamp it."
      )
    ).toBeInTheDocument()
    expect(acpUpdatePiConfig).not.toHaveBeenCalled()
    expect(onClose).not.toHaveBeenCalled()
  })

  it("offers the levels most providers take when reasoning is turned on", async () => {
    const config = own()
    config.defaultModel = "old"
    await open(config)
    expect(screen.queryByRole("group", { name: "Available levels" })).toBeNull()
    fireEvent.click(screen.getByRole("switch", { name: "Reasoning" }))
    const levels = within(
      screen.getByRole("group", { name: "Available levels" })
    )
    expect(levels.getByRole("button", { name: "high" })).toHaveAttribute(
      "aria-pressed",
      "true"
    )
  })
})

describe("Pi's files", () => {
  it("are not read from a folder that depends on where Pi is started", async () => {
    const agent = agentInfo({
      agent_type: "pi",
      name: "Pi",
      env: { PI_CODING_AGENT_DIR: "./pi" },
    })
    showSection(agentPage(agent), <PiWay onClose={() => {}} />)
    expect(
      screen.getByText(/^Use an absolute Pi agent directory/)
    ).toBeInTheDocument()
    expect(loadPiConfig).not.toHaveBeenCalled()
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull()
  })

  it("say why they could not be read", async () => {
    vi.mocked(loadPiConfig).mockRejectedValue(new Error("no permission"))
    const agent = agentInfo({ agent_type: "pi", name: "Pi" })
    showSection(agentPage(agent), <PiWay onClose={() => {}} />)
    expect(
      await screen.findByText("Couldn't read Pi's settings: no permission")
    ).toBeInTheDocument()
  })
})
