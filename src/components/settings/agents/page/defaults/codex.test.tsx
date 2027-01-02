import {
  cleanup,
  fireEvent,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { parse } from "smol-toml"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { codexBundledCatalog } from "@/lib/api"
import type { AcpAgentInfo, CodexSandboxSettings } from "@/lib/types"

import {
  agentInfo,
  agentPage,
  configWritten,
  showSection,
} from "../test-fixtures"
import { discardTexts } from "../text-drafts"
import { CodexDefaults } from "./codex"

// What isn't answered below never settles: nothing reaches a backend.
vi.mock("@/lib/api", async (orig) =>
  Object.fromEntries(
    Object.entries(await orig<Record<string, unknown>>()).map(
      ([name, value]) => [
        name,
        typeof value === "function"
          ? vi.fn(() => new Promise(() => {}))
          : value,
      ]
    )
  )
)

const API_KEY = JSON.stringify({ OPENAI_API_KEY: "••••test" })
const CHATGPT = JSON.stringify({ auth_mode: "chatgpt", OPENAI_API_KEY: null })

const CONFIG = [
  "# mine",
  'model = "gpt-5.5"',
  'model_provider = "codeg"',
  "",
  "[model_providers.codeg]",
  'base_url = "https://relay.example/v1"',
  'name = "codeg"',
  'wire_api = "responses"',
  "requires_openai_auth = true",
  "",
].join("\n")

const NOTHING_SET: CodexSandboxSettings = {
  approval_policy: null,
  granular: null,
  sandbox_mode: null,
  workspace_write: {
    writable_roots: [],
    network_access: false,
    exclude_tmpdir_env_var: false,
    exclude_slash_tmp: false,
  },
  shadowed_by_default_permissions: false,
  has_permissions_table: false,
}

function open(more: Partial<AcpAgentInfo> = {}) {
  const page = agentPage(
    agentInfo({
      agent_type: "codex",
      name: "Codex CLI",
      codex_auth_json: API_KEY,
      codex_config_toml: CONFIG,
      codex_sandbox_settings: NOTHING_SET,
      ...more,
    })
  )
  showSection(page, <CodexDefaults />)
  return page
}

const sandbox = (more: Partial<CodexSandboxSettings>) => ({
  codex_sandbox_settings: { ...NOTHING_SET, ...more },
})

beforeEach(() => {
  vi.clearAllMocks()
  discardTexts()
  vi.spyOn(console, "error").mockImplementation(() => {})
  vi.mocked(codexBundledCatalog).mockResolvedValue([
    { slug: "gpt-5.5", display_name: "GPT-5.5", visibility: "list" },
    { slug: "gpt-5.5-mini", display_name: "GPT-5.5 mini", visibility: "list" },
  ])
})

describe("the sandbox and approvals", () => {
  // Codex refuses to load a config that has it.
  it("names a retired policy, says it has to go and never offers it", async () => {
    const page = open(sandbox({ approval_policy: "untrusted" }))
    expect(
      screen.getByText(/^codex no longer accepts untrusted/)
    ).toBeInTheDocument()
    const user = userEvent.setup()
    const policy = screen.getByRole("combobox", { name: "Approval policy" })
    expect(policy).toHaveTextContent("Untrusted — no longer supported by codex")
    await user.click(policy)
    expect(
      await screen.findByRole("option", { name: /^Untrusted/ })
    ).toHaveAttribute("aria-disabled", "true")
    await user.click(screen.getByRole("option", { name: /^On request/ }))
    expect(configWritten(page)).toEqual({
      params: {
        codex_sandbox: { approvalPolicy: "on-request", granular: null },
      },
      known: sandbox({ approval_policy: "on-request" }),
    })
  })

  it("doesn't offer it to a config without it", async () => {
    open()
    await userEvent.click(
      screen.getByRole("combobox", { name: "Approval policy" })
    )
    await screen.findByRole("option", { name: /^On request/ })
    expect(screen.queryByRole("option", { name: /^Untrusted/ })).toBeNull()
  })

  it("stores the five granular switches together", () => {
    const granular = {
      sandbox_approval: true,
      rules: true,
      skill_approval: false,
      request_permissions: false,
      mcp_elicitations: true,
    }
    const page = open(sandbox({ granular }))
    fireEvent.click(
      screen.getByRole("switch", { name: "Skill script prompts" })
    )
    expect(configWritten(page)?.params).toEqual({
      codex_sandbox: {
        approvalPolicy: null,
        granular: { ...granular, skill_approval: true },
      },
    })
    // One that failed before it isn't sent along: the others are as stored.
    const now = { ...granular, rules: false }
    expect(
      configWritten(page, 0, { ...page.agent, ...sandbox({ granular: now }) })
        ?.params
    ).toEqual({
      codex_sandbox: {
        approvalPolicy: null,
        granular: { ...now, skill_approval: true },
      },
    })
  })

  it("takes only folders that don't depend on where Codex is started", () => {
    const page = open()
    const roots = screen.getByRole("textbox", {
      name: "Extra writable folders",
    })
    fireEvent.change(roots, { target: { value: "/srv/cache\ndocs" } })
    expect(screen.getByText(/^Must be an absolute path/)).toHaveTextContent(
      "docs"
    )
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled()

    fireEvent.change(roots, { target: { value: "/srv/cache\n" } })
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    expect(configWritten(page)?.params).toEqual({
      codex_sandbox: { writableRoots: ["/srv/cache"] },
    })
    // What is typed stays there until it is stored.
    expect(page.writeConfig).toHaveBeenCalledWith(
      "codex",
      expect.anything(),
      false
    )
  })

  it("leaves out what the sandbox mode has no use for", () => {
    open(sandbox({ sandbox_mode: "read-only" }))
    expect(screen.queryByText("Extra writable folders")).toBeNull()
    expect(
      screen.queryByRole("switch", { name: "Allow network access" })
    ).toBeNull()
  })

  it("says so when a permissions profile overrules the mode", () => {
    open(sandbox({ shadowed_by_default_permissions: true }))
    expect(
      screen.getByText(/^config.toml sets default_permissions/)
    ).toBeInTheDocument()
    expect(
      screen.getByRole("combobox", { name: "Sandbox mode" })
    ).toBeDisabled()
  })
})

describe("the context", () => {
  const large = () => screen.getByRole("switch", { name: "1M context" })
  const threshold = () =>
    screen.getByRole("textbox", { name: "Auto-compact threshold" })
  const type = (text: string) =>
    fireEvent.change(threshold(), { target: { value: text } })
  const save = () => screen.getByRole("button", { name: "Save" })
  const written = (page: ReturnType<typeof open>) =>
    configWritten(page)?.params?.codex_config_toml ?? ""

  it("is made larger by one key", () => {
    const page = open()
    expect(large()).not.toBeChecked()
    expect(screen.queryByText(/tokens now/)).toBeNull()
    fireEvent.click(large())
    expect(parse(written(page))).toEqual({
      ...parse(CONFIG),
      model_context_window: 1000000,
    })
    expect(configWritten(page)?.params?.codex_config_toml_baseline).toBe(CONFIG)
  })

  it("is the model's own again without that key", () => {
    const page = open({
      codex_config_toml: `model_context_window = 1_000_000\n${CONFIG}`,
    })
    expect(large()).toBeChecked()
    expect(screen.queryByText(/tokens now/)).toBeNull()
    fireEvent.click(large())
    expect(written(page)).toBe(CONFIG)
  })

  it("names another window the file has", () => {
    const page = open({
      codex_config_toml: `model_context_window = 400000\n${CONFIG}`,
    })
    expect(large()).not.toBeChecked()
    expect(screen.getByText(/Set to 400,000 tokens now/)).toBeInTheDocument()
    fireEvent.click(large())
    expect(written(page)).toBe(`model_context_window = 1000000\n${CONFIG}`)
  })

  it("is large with a window above that, too", () => {
    open({ codex_config_toml: `model_context_window = 2000000\n${CONFIG}` })
    expect(large()).toBeChecked()
    expect(screen.getByText(/Set to 2,000,000 tokens now/)).toBeInTheDocument()
  })

  it("is compacted at the number of tokens typed", () => {
    const page = open()
    expect(threshold()).toHaveValue("")
    type("800,000")
    fireEvent.click(save())
    expect(parse(written(page))).toEqual({
      ...parse(CONFIG),
      model_auto_compact_token_limit: 800000,
    })
    // What is typed stays there until it is stored.
    expect(page.writeConfig).toHaveBeenCalledWith(
      "codex",
      expect.anything(),
      false
    )
  })

  it("is compacted when Codex decides once the field is emptied", () => {
    const page = open({
      codex_config_toml: `model_auto_compact_token_limit = 800000\n${CONFIG}`,
    })
    expect(threshold()).toHaveValue("800000")
    type("")
    fireEvent.click(save())
    expect(written(page)).toBe(CONFIG)
  })

  it("takes nothing but a number of tokens", () => {
    const page = open()
    type("80%")
    expect(
      screen.getByText("Enter a whole number above zero.")
    ).toBeInTheDocument()
    expect(save()).toBeDisabled()
    fireEvent.keyDown(threshold(), { key: "Enter" })
    expect(page.writeConfig).not.toHaveBeenCalled()
  })

  it("is there for a ChatGPT sign-in too", () => {
    const page = open({ codex_auth_json: CHATGPT, codex_config_toml: null })
    expect(threshold()).toBeInTheDocument()
    fireEvent.click(large())
    expect(written(page)).toBe("model_context_window = 1000000\n")
  })
})

describe("the safety prompts that are left", () => {
  it("are skipped by a switch that says what it risks", () => {
    const name = "Skip the remaining safety prompts"
    const variable = "CODEG_SKIP_SAFETY_CHECKS"
    const page = open()
    expect(screen.getByText(/In Full Access, Codex still asks/)).toBeVisible()
    expect(screen.queryByText(/^Risk:/)).toBeNull()
    fireEvent.click(screen.getByRole("switch", { name }))
    expect(page.writeEnv).toHaveBeenCalledWith("codex", { [variable]: "true" })
    cleanup()

    open({ env: { [variable]: "true" } })
    expect(screen.getByRole("switch", { name })).toBeChecked()
    expect(screen.getByText(/^Risk:/)).toBeVisible()
  })
})

describe("the suggested next message", () => {
  const suggestions = () =>
    screen.getByRole("switch", { name: "Suggest the next message" })
  const variable = "CODEX_ACP_PROMPT_SUGGESTIONS"

  it("is on until it is turned off, whatever Codex signs in with", () => {
    const page = open({
      codex_auth_json: CHATGPT,
      codex_config_toml: 'model = "gpt-5.5"\n',
    })
    expect(suggestions()).toBeChecked()
    fireEvent.click(suggestions())
    expect(page.writeEnv).toHaveBeenCalledWith("codex", {
      [variable]: "false",
    })
    expect(page.writeConfig).not.toHaveBeenCalled()
  })

  // It was a variable of the adapter Codex ran through before.
  it("shows a variable set by hand, and takes it out", () => {
    const page = open({ env: { [variable]: "False" } })
    expect(suggestions()).not.toBeChecked()
    fireEvent.click(suggestions())
    expect(page.writeEnv).toHaveBeenCalledWith("codex", { [variable]: null })
  })
})

describe("the WebSocket switch", () => {
  const websocket = () => screen.queryByRole("switch", { name: /WebSocket/ })

  it("writes one key, on the provider in use", () => {
    const page = open()
    fireEvent.click(websocket()!)
    const params = configWritten(page)?.params
    const before = parse(CONFIG) as {
      model_providers: { codeg: Record<string, unknown> }
    }
    expect(parse(params?.codex_config_toml ?? "")).toEqual({
      ...before,
      model_providers: {
        codeg: { ...before.model_providers.codeg, supports_websockets: true },
      },
    })
    // Told apart from a key somebody else moved.
    expect(params?.codex_config_toml_baseline).toBe(CONFIG)
  })

  it("starts from the file as it is when its turn comes", () => {
    const page = open()
    fireEvent.click(websocket()!)
    const now = `sandbox_mode = "read-only"\n${CONFIG}`
    const params = configWritten(page, 0, {
      ...page.agent,
      codex_config_toml: now,
    })?.params
    expect(params?.codex_config_toml_baseline).toBe(now)
    expect(parse(params?.codex_config_toml ?? "")).toMatchObject({
      sandbox_mode: "read-only",
      model_providers: { codeg: { supports_websockets: true } },
    })
  })

  // The key of a provider is in config.toml; auth.json holds the sign-in.
  it("is there for a provider with a key beside a ChatGPT sign-in", async () => {
    open({
      codex_auth_json: CHATGPT,
      codex_config_toml: `${CONFIG}experimental_bearer_token = "••••test"\n`,
    })
    expect(websocket()).toBeInTheDocument()
    expect(
      await screen.findByText("Models on the terminal's connection")
    ).toBeInTheDocument()
  })

  it.each([
    [
      "one of Codex's own providers",
      { codex_config_toml: 'model_provider = "openai"\n' },
    ],
    [
      "a ChatGPT sign-in",
      { codex_auth_json: CHATGPT, codex_config_toml: 'model = "gpt-5.5"\n' },
    ],
    ["a provider used with the ChatGPT sign-in", { codex_auth_json: CHATGPT }],
  ])("isn't there for %s", (_, more) => {
    open(more)
    expect(websocket()).toBeNull()
  })
})

describe("the models of its own settings", () => {
  const model = async (name: string) =>
    within(
      (await screen.findByText(name)).closest<HTMLElement>("[data-model-row]")!
    )
  async function save(page: ReturnType<typeof open>) {
    fireEvent.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() => expect(page.writeConfig).toHaveBeenCalledTimes(1))
    return configWritten(page)?.params ?? {}
  }

  it("aren't shown for a ChatGPT sign-in, which runs on Codex's own list", () => {
    open({ codex_auth_json: CHATGPT })
    expect(screen.queryByText("Models on the terminal's connection")).toBeNull()
  })

  // The backend writes the list and root `model` from it.
  it("leave config.toml alone once the list was changed", async () => {
    const page = open()
    const mini = await model("GPT-5.5 mini")
    fireEvent.click(mini.getByRole("button", { name: "Set as default" }))
    fireEvent.click(mini.getByRole("button", { name: "Remove" }))
    const saved = await save(page)
    expect(saved).not.toHaveProperty("codex_config_toml")
    expect(JSON.parse(saved.codex_model_catalog ?? "")).toMatchObject({
      customs: [],
      excludedOfficials: ["gpt-5.5-mini"],
    })
  })

  it("have the star where config.toml has it, and move it there", async () => {
    const before = CONFIG.replace('model = "gpt-5.5"', 'model = "gpt-5.5-mini"')
    const page = open({ codex_config_toml: before })
    const star = { name: "Set as default" }
    expect((await model("GPT-5.5 mini")).queryByRole("button", star)).toBeNull()
    // The other one's.
    fireEvent.click(screen.getByRole("button", star))
    const saved = await save(page)
    expect(saved.codex_config_toml?.trimEnd()).toBe(CONFIG.trimEnd())
    expect(saved.codex_config_toml_baseline).toBe(before)
  })

  it("stay as typed when the save is refused, and say why", async () => {
    const page = open()
    vi.mocked(page.writeConfig).mockRejectedValue(
      new Error(
        'no model is left\n[codexCatalog] {"code":"no_usable_models","params":{}}'
      )
    )
    fireEvent.click(
      (await model("GPT-5.5 mini")).getByRole("button", { name: "Remove" })
    )
    await save(page)
    expect(
      await screen.findByText(/^No usable models: every entry is hidden/)
    ).toBeInTheDocument()
    expect(screen.getByRole("button", { name: "Save" })).toBeEnabled()
  })
})
