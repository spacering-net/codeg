import { fireEvent, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { acpUpdateClaudeModelPicker, listProviderModels } from "@/lib/api"
import type { AcpAgentInfo } from "@/lib/types"

import {
  agentInfo,
  agentPage,
  configWritten,
  showSection,
} from "../test-fixtures"
import { discardTexts } from "../text-drafts"
import { ClaudeDefaults } from "./claude"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  acpUpdateClaudeModelPicker: vi.fn(async () => 0),
  listProviderModels: vi.fn(),
}))

function open(more: Partial<AcpAgentInfo> = {}) {
  const page = agentPage(
    agentInfo({ agent_type: "claude_code", name: "Claude Code", ...more })
  )
  showSection(page, <ClaudeDefaults />)
  return page
}

const GATEWAY = {
  env: {
    ANTHROPIC_BASE_URL: "https://gateway.test",
    ANTHROPIC_AUTH_TOKEN: "••••-key",
  },
  claude_model_picker: ["mine"],
}

const save = () => fireEvent.click(screen.getByRole("button", { name: "Save" }))

beforeEach(() => {
  vi.clearAllMocks()
  discardTexts()
})

describe("the models of its own settings", () => {
  it("lists the gateway's models the way Claude signs its requests", async () => {
    vi.mocked(listProviderModels).mockResolvedValue({
      url: "https://gateway.test/v1/models",
      models: [{ id: "glm-5.2" }, { id: "kimi-k3" }],
    })
    const page = open(GATEWAY)
    const user = userEvent.setup()
    // Nothing is asked before a list is opened.
    expect(listProviderModels).not.toHaveBeenCalled()
    await user.click(screen.getByRole("button", { name: "Choose models…" }))
    await waitFor(() =>
      expect(listProviderModels).toHaveBeenCalledWith({
        protocol: "anthropic",
        baseUrl: "https://gateway.test",
        keySource: {
          kind: "agentOwn",
          agentType: "claude_code",
          masked: "••••-key",
        },
        keyHeader: "bearer",
      })
    )
    const picker = within(
      await screen.findByRole("dialog", { name: "Choose models" })
    )
    const row = (await picker.findByText("kimi-k3")).closest("label")!
    await user.click(within(row).getByRole("checkbox"))
    // The one the gateway doesn't list stays.
    await user.click(picker.getByRole("button", { name: "Use 2 models" }))

    save()
    await waitFor(() =>
      expect(acpUpdateClaudeModelPicker).toHaveBeenCalledWith([
        "mine",
        "kimi-k3",
      ])
    )
    // The tiers were not touched.
    expect(page.writeConfig).not.toHaveBeenCalled()
  })

  it("stores a tier's model as Claude's variable, and leaves the rows", async () => {
    const page = open(GATEWAY)
    fireEvent.change(screen.getByLabelText("Default Fable Model"), {
      target: { value: "glm-5.2" },
    })
    save()
    await waitFor(() => expect(page.writeConfig).toHaveBeenCalledTimes(1))
    expect(configWritten(page)?.env).toMatchObject({
      ANTHROPIC_DEFAULT_FABLE_MODEL: "glm-5.2",
      ANTHROPIC_DEFAULT_OPUS_MODEL: null,
    })
    expect(acpUpdateClaudeModelPicker).not.toHaveBeenCalled()
  })

  it("has nothing to ask without an endpoint of its own", () => {
    open()
    expect(screen.queryByRole("button", { name: "Choose models…" })).toBeNull()
  })
})

describe("the safety prompts that are left", () => {
  const skip = () =>
    screen.getByRole("switch", { name: "Skip the remaining safety prompts" })
  const variable = "CODEG_SKIP_SAFETY_CHECKS"

  it("are the user's to answer until Codeg is to", () => {
    const page = open()
    expect(skip()).not.toBeChecked()
    expect(screen.getByText(/In Bypass permissions/)).toBeVisible()
    expect(screen.queryByText(/^Risk:/)).toBeNull()
    fireEvent.click(skip())
    // Codeg's own: settings.json isn't touched.
    expect(page.writeEnv).toHaveBeenCalledWith("claude_code", {
      [variable]: "true",
    })
    expect(page.writeConfig).not.toHaveBeenCalled()
  })

  it("say what skipping them risks while it is on", () => {
    const page = open({ env: { [variable]: "true" } })
    expect(skip()).toBeChecked()
    expect(screen.getByText(/^Risk:/)).toBeVisible()
    fireEvent.click(skip())
    expect(page.writeEnv).toHaveBeenCalledWith("claude_code", {
      [variable]: null,
    })
  })
})

describe("the suggested next message", () => {
  const suggestions = () =>
    screen.getByRole("switch", { name: "Suggest the next message" })
  const variable = "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION"

  it("is turned off by Claude's variable", () => {
    const page = open({ config_json: '{"theme":"dark"}' })
    expect(suggestions()).toBeChecked()
    fireEvent.click(suggestions())
    const change = configWritten(page)
    expect(change?.env).toEqual({ [variable]: "false" })
    expect(JSON.parse(change?.params?.config_json ?? "")).toEqual({
      env: { [variable]: "false" },
    })
  })

  it("is turned on by taking out whatever turned it off", () => {
    const page = open({
      env: { [variable]: "false" },
      config_json: JSON.stringify({
        theme: "dark",
        promptSuggestionEnabled: false,
        env: { [variable]: "0", OTHER: "1" },
      }),
    })
    expect(suggestions()).not.toBeChecked()
    fireEvent.click(suggestions())
    const change = configWritten(page)
    expect(change?.env).toEqual({ [variable]: null })
    expect(JSON.parse(change?.params?.config_json ?? "")).toEqual({
      promptSuggestionEnabled: null,
      env: { [variable]: null },
    })
  })
})

describe("how long the prompt cache lives", () => {
  const main = () =>
    screen.getByRole("switch", { name: "1-hour cache for the main agent" })

  it.each([
    ["on writes 1h", {}, "1h"],
    ["off takes the key out", { promptCacheTtl: "1h" }, null],
  ])("%s, and nothing else of the file", (_, held, written) => {
    const page = open({
      config_json: JSON.stringify({ theme: "dark", ...held }),
    })
    fireEvent.click(main())
    const change = configWritten(page)
    expect(JSON.parse(change?.params?.config_json ?? "")).toEqual({
      promptCacheTtl: written,
    })
    expect(change?.env).toBeUndefined()
  })

  it("can't be changed while settings.json is not valid", () => {
    open({ config_json: "{ broken" })
    expect(main()).toBeDisabled()
    expect(
      screen.getByRole("switch", { name: "1-hour cache for subagents" })
    ).toBeDisabled()
    // The models are in that file too; the summaries are not.
    expect(screen.queryByText("Models on the terminal's connection")).toBeNull()
    expect(
      screen.getByRole("switch", { name: "Show Claude's thinking summaries" })
    ).toBeEnabled()
  })
})
