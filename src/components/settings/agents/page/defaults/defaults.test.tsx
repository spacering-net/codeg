import { fireEvent, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { acpCursorListModels, listProviderModels } from "@/lib/api"
import type { AcpAgentInfo } from "@/lib/types"

import {
  agentInfo,
  agentPage,
  configWritten,
  showSection,
} from "../test-fixtures"
import { discardTexts } from "../text-drafts"
import { AgentDefaults, hasDefaults } from "./index"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  acpCursorListModels: vi.fn(),
  listProviderModels: vi.fn(),
}))

function open(more: Partial<AcpAgentInfo> & Pick<AcpAgentInfo, "agent_type">) {
  const page = agentPage(agentInfo(more))
  showSection(page, <AgentDefaults agentType={more.agent_type} />)
  return page
}

async function pick(field: string, option: string | RegExp) {
  const user = userEvent.setup()
  await user.click(screen.getByRole("combobox", { name: field }))
  await user.click(await screen.findByRole("option", { name: option }))
}

beforeEach(() => {
  vi.clearAllMocks()
  discardTexts()
})

it("has nothing for an agent whose model and mode are picked in the composer", () => {
  expect(hasDefaults("kiro")).toBe(true)
  expect(hasDefaults("zcode")).toBe(false)
  expect(hasDefaults("custom:goose")).toBe(false)
})

describe("Cline", () => {
  const relay = {
    apiProvider: "openai-compatible",
    apiKey: "••••elay",
    model: "glm-5.2",
    apiBaseUrl: "https://relay.test/v1",
  }
  const cline = (config: object) =>
    open({ agent_type: "cline", config_json: JSON.stringify(config) })

  it("picks its list from the endpoint's and stores it whole", async () => {
    vi.mocked(listProviderModels).mockResolvedValue({
      url: "https://relay.test/v1/models",
      models: [{ id: "glm-5.2" }, { id: "kimi-k3" }],
    })
    const page = cline({ ...relay, models: ["glm-5.2", "old"] })
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: "Choose models…" }))
    await waitFor(() =>
      expect(listProviderModels).toHaveBeenCalledWith({
        protocol: "openai",
        baseUrl: "https://relay.test/v1",
        keySource: {
          kind: "agentOwn",
          agentType: "cline",
          masked: "••••elay",
        },
        keyHeader: null,
      })
    )
    const picker = within(await screen.findByRole("dialog"))
    for (const id of ["kimi-k3", "old"]) {
      const row = (await picker.findByText(id)).closest("label")!
      await user.click(within(row).getByRole("checkbox"))
    }
    await user.click(picker.getByRole("button", { name: "Use 2 models" }))

    expect(page.writeConfig).toHaveBeenCalledTimes(1)
    const { params } = configWritten(page) ?? {}
    expect(JSON.parse(params?.config_json ?? "")).toEqual({
      ...relay,
      models: ["glm-5.2", "kimi-k3"],
    })
  })

  it("has no list for a provider Cline knows the models of", () => {
    cline({ apiProvider: "anthropic", apiKey: "••••", model: "m" })
    expect(screen.queryByText("Models in Cline's list")).toBeNull()
  })
})

describe("Cursor", () => {
  const listed = (ids: string[]) => ({
    models: ids.map((id) => ({ id, label: id, is_default: id === "auto" })),
    default_model: "auto",
    error: null,
  })
  const cursor = (model: string, more: Partial<AcpAgentInfo> = {}) =>
    open({ agent_type: "cursor", env: { CURSOR_MODEL: model }, ...more })

  it("splits the stored model into what its family varies in", async () => {
    vi.mocked(acpCursorListModels).mockResolvedValue(
      listed([
        "auto",
        "claude-opus-5-high",
        "claude-opus-5-high-fast",
        "claude-opus-5-thinking-high",
        "claude-opus-5-thinking-max",
      ])
    )
    const page = cursor("claude-opus-5-thinking-high")
    expect(
      await screen.findByRole("combobox", { name: "Fast" })
    ).toBeInTheDocument()
    expect(
      screen.getByRole("combobox", { name: "Thinking" })
    ).toHaveTextContent("On")
    // What `--model` gets, for the combinations that don't exist.
    expect(screen.getByText("claude-opus-5-thinking-high")).toBeInTheDocument()
    await pick("Effort", "Max")
    expect(page.writeEnv).toHaveBeenCalledWith("cursor", {
      CURSOR_MODEL: "claude-opus-5-thinking-max",
    })
  })

  it("asks for no variant of a model without any", async () => {
    vi.mocked(acpCursorListModels).mockResolvedValue(listed(["auto"]))
    cursor("auto")
    await waitFor(() => expect(acpCursorListModels).toHaveBeenCalled())
    for (const name of ["Thinking", "Effort", "Fast"]) {
      expect(screen.queryByRole("combobox", { name })).toBeNull()
    }
  })

  it("says why there is no list, and doesn't ask a CLI that isn't there", async () => {
    vi.mocked(acpCursorListModels).mockResolvedValue({
      models: [],
      default_model: null,
      error: "not signed in",
    })
    cursor("")
    expect(
      await screen.findByText(/Model list unavailable.*not signed in/)
    ).toBeInTheDocument()
    vi.mocked(acpCursorListModels).mockClear()
    cursor("", { installed_version: null })
    expect(acpCursorListModels).not.toHaveBeenCalled()
  })

  it("stores the rules one by one, and leaves the other list alone", async () => {
    vi.mocked(acpCursorListModels).mockResolvedValue(listed(["auto"]))
    const page = cursor("", {
      cursor_settings: {
        sandbox_mode: null,
        permissions_allow: ["Shell(git)"],
        permissions_deny: ["Read(.env*)"],
      },
    })
    fireEvent.change(screen.getByRole("textbox", { name: "Allow rules" }), {
      target: { value: "Shell(git)\n\n Read(src/**) \n" },
    })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() => expect(page.writeConfig).toHaveBeenCalledTimes(1))
    expect(configWritten(page)?.params).toEqual({
      cursor_structured: { permissionsAllow: ["Shell(git)", "Read(src/**)"] },
    })
  })
})

describe("Antigravity", () => {
  const credits = () => screen.queryByRole("switch", { name: "Use AI credits" })

  it("puts the credits into its own settings, and only them", async () => {
    const page = open({
      agent_type: "antigravity",
      config_json: JSON.stringify({ theme: "dark" }),
    })
    fireEvent.click(credits()!)
    await waitFor(() => expect(page.writeConfig).toHaveBeenCalled())
    const change = configWritten(page)
    expect(JSON.parse(change?.params?.config_json ?? "")).toEqual({
      useG1Credits: true,
    })
    expect(change?.env).toBeUndefined()
  })

  it("has no credits with a key, which Google Cloud bills", () => {
    open({
      agent_type: "antigravity",
      env: { AGY_AUTH_METHOD: "gemini-api-key" },
    })
    expect(credits()).toBeNull()
  })
})

it("Kiro is told either way whether to ask", async () => {
  const page = open({
    agent_type: "kiro",
    env: { KIRO_TRUST_ALL_TOOLS: "1", OTHER: "keep" },
  })
  await pick("Permission mode", /^Ask before running tools/)
  expect(page.writeEnv).toHaveBeenCalledWith("kiro", {
    KIRO_TRUST_ALL_TOOLS: "0",
  })
})

it("Grok compacts at a share, or as it does by itself", async () => {
  const page = open({ agent_type: "grok" })
  const threshold = screen.getByRole("textbox")
  fireEvent.change(threshold, { target: { value: "120" } })
  expect(
    screen.getByText("Enter a whole number from 0 to 100.")
  ).toBeInTheDocument()
  expect(screen.getByRole("button", { name: "Save" })).toBeDisabled()
  fireEvent.change(threshold, { target: { value: "70" } })
  fireEvent.click(screen.getByRole("button", { name: "Save" }))
  await waitFor(() => expect(page.writeConfig).toHaveBeenCalled())
  expect(configWritten(page)?.params?.grok_structured).toMatchObject({
    autoCompactThresholdPercent: 70,
  })
})
