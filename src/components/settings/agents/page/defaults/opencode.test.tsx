import { act, fireEvent, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { beforeEach, describe, expect, it, vi } from "vitest"

import arMessages from "@/i18n/messages/ar.json"
import deMessages from "@/i18n/messages/de.json"
import enMessages from "@/i18n/messages/en.json"
import esMessages from "@/i18n/messages/es.json"
import frMessages from "@/i18n/messages/fr.json"
import jaMessages from "@/i18n/messages/ja.json"
import koMessages from "@/i18n/messages/ko.json"
import ptMessages from "@/i18n/messages/pt.json"
import ruMessages from "@/i18n/messages/ru.json"
import zhCNMessages from "@/i18n/messages/zh-CN.json"
import zhTWMessages from "@/i18n/messages/zh-TW.json"
import { opencodeListIntegrations, opencodeProviderCatalog } from "@/lib/api"

import {
  agentInfo,
  agentPage,
  configWritten,
  showSection,
} from "../test-fixtures"
import { discardTexts } from "../text-drafts"
import { OpenCodeDefaults } from "./opencode"

vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  opencodeListIntegrations: vi.fn(),
  opencodeProviderCatalog: vi.fn(),
}))

async function open(config: unknown) {
  const page = agentPage(
    agentInfo({
      agent_type: "open_code",
      name: "OpenCode",
      config_json: typeof config === "string" ? config : JSON.stringify(config),
    })
  )
  showSection(page, <OpenCodeDefaults />)
  await act(async () => {})
  /** The config as it was last written. */
  const written = () => {
    const last = vi.mocked(page.writeConfig).mock.calls.length - 1
    return JSON.parse(configWritten(page, last)?.params?.config_json ?? "")
  }
  return { page, written }
}

beforeEach(() => {
  vi.clearAllMocks()
  discardTexts()
  vi.mocked(opencodeListIntegrations).mockResolvedValue([])
  vi.mocked(opencodeProviderCatalog).mockResolvedValue([])
})

describe("the default models", () => {
  it.each([
    ["model", { disabled: true }, []],
    [
      "provider",
      {},
      [{ action: "provider.use", resource: "relay", effect: "deny" }],
    ],
  ])("leave out a switched-off %s", async (_, model, policies) => {
    await open({
      providers: {
        relay: {
          package: "aisdk:@ai-sdk/openai-compatible",
          name: "Relay",
          settings: { baseURL: "https://relay.test/v1" },
          models: { "glm-5.2": model, old: model },
        },
      },
      policies,
    })
    const user = userEvent.setup()
    const inputs = screen.getAllByPlaceholderText("provider/model-id")
    expect(inputs).toHaveLength(2)
    for (const input of inputs) {
      await user.click(input)
      expect(screen.queryAllByRole("option", { name: /relay\// })).toEqual([])
      await user.keyboard("{Escape}")
    }
  })
})

describe("the tokens kept free", () => {
  const field = () => screen.getByLabelText("Reserved tokens")
  const type = (value: string) =>
    fireEvent.change(field(), { target: { value } })
  const save = () => screen.getByRole("button", { name: "Save" })

  it.each([
    ["12.5%", "12.5%"],
    ["20000", 20000],
  ])("are stored from %s", async (typed, stored) => {
    const { written } = await open({ compaction: { auto: false } })
    type(typed)
    fireEvent.click(save())
    await waitFor(() =>
      expect(written()).toEqual({
        compaction: { auto: false, buffer: stored },
      })
    )
  })

  it("show what is stored, and go with an empty field", async () => {
    const { written } = await open({ compaction: { buffer: "20%" } })
    expect(field()).toHaveValue("20%")
    type("")
    fireEvent.click(save())
    await waitFor(() => expect(written()).toEqual({}))
  })

  // OpenCode doesn't start on a share it can't take.
  it.each(["100%", "12.5", "16K"])("refuse %s", async (typed) => {
    await open({})
    type(typed)
    expect(save()).toBeDisabled()
    expect(field()).toHaveValue(typed)
    expect(
      screen.getByText("Enter a whole number, or a share from 1% to 99%.")
    ).toBeInTheDocument()
  })

  it.each([
    ["ar", arMessages],
    ["de", deMessages],
    ["en", enMessages],
    ["es", esMessages],
    ["fr", frMessages],
    ["ja", jaMessages],
    ["ko", koMessages],
    ["pt", ptMessages],
    ["ru", ruMessages],
    ["zh-CN", zhCNMessages],
    ["zh-TW", zhTWMessages],
  ] as const)("are explained in %s the way the field takes them", (_, all) => {
    const hint = all.AcpAgentSettings.openCode.behavior.hints.reserved
    for (const literal of ["20000", "1%", "99%", "20%", "15%", "16000"]) {
      expect(hint).toContain(`<code>${literal}</code>`)
    }
    expect(hint).not.toMatch(/16\s?K|16[,.\s]000/)
  })
})

describe("how a session works", () => {
  it("keeps at least a line of a tool's output", async () => {
    await open({})
    fireEvent.change(screen.getByLabelText("Tool output line limit"), {
      target: { value: "0" },
    })
    expect(screen.getByText("The smallest value is 1.")).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled()
  })

  it("takes a switch out of the file when it is OpenCode's own default", async () => {
    const { written } = await open({ snapshots: false, model: "a/b" })
    fireEvent.click(
      screen.getByRole("switch", { name: "Filesystem snapshots" })
    )
    await waitFor(() => expect(written()).toEqual({ model: "a/b" }))
  })

  it("changes the file as it is when its turn comes", async () => {
    const { page } = await open({ snapshots: false })
    fireEvent.click(
      screen.getByRole("switch", { name: "Filesystem snapshots" })
    )
    const { params } =
      configWritten(page, 0, {
        ...page.agent,
        config_json: '{"snapshots": false, "model": "a/b"}',
      }) ?? {}
    expect(JSON.parse(params?.config_json ?? "")).toEqual({ model: "a/b" })
    // One nobody can read any more isn't written over.
    expect(() =>
      configWritten(page, 0, { ...page.agent, config_json: "{ broken" })
    ).toThrow(/has a syntax error/)
  })

  it("is locked while the file can't be read", async () => {
    await open("{ broken")
    expect(
      screen.getByText(/^OpenCode’s settings file isn’t valid JSON/)
    ).toBeInTheDocument()
    expect(
      screen.getByRole("switch", { name: "Auto-compaction" })
    ).toBeDisabled()
    expect(screen.getByLabelText("Default agent")).toBeDisabled()
  })
})
