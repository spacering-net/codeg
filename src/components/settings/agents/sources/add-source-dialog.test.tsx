import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { useState } from "react"
import { toast } from "sonner"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"
import {
  DEFAULT_SOURCE_POLICY,
  type AuthState,
  type KindSources,
} from "@/lib/agent-contract"
import { listProviderModels } from "@/lib/api"
import { refreshAgentReadiness } from "@/lib/api/agent-readiness"
import {
  createModelProvider,
  listModelProviders,
} from "@/lib/api/model-providers"
import {
  addBuiltInSource,
  addFoundSource,
  addKeySource,
  addLoginSource,
  addProviderSource,
  cancelAddSource,
  finishAddSource,
  listBuiltInProviders,
  listSources,
  removeSource,
  setSourcePolicy,
  updateSource,
} from "@/lib/api/sources"
import { nativeProviderLabel } from "@/lib/source-label"
import type { ModelProviderInfo } from "@/lib/types"
import { resetSourcesForTest } from "@/stores/sources-store"

import { AddSourceDialog, type AddStart } from "./add-source-dialog"
import { modelValueFor } from "./source-models"
import { waysOf } from "./source-ways"
import { claude, ready, source } from "./test-fixtures"

vi.mock("@/lib/api/sources", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/sources")>()),
  addBuiltInSource: vi.fn(),
  addFoundSource: vi.fn(),
  addKeySource: vi.fn(),
  addLoginSource: vi.fn(),
  addProviderSource: vi.fn(),
  cancelAddSource: vi.fn(),
  finishAddSource: vi.fn(),
  listBuiltInProviders: vi.fn(),
  listSources: vi.fn(),
  removeSource: vi.fn(),
  setSourcePolicy: vi.fn(),
  updateSource: vi.fn(),
}))
vi.mock("@/lib/api/agent-readiness", () => ({
  refreshAgentReadiness: vi.fn(),
}))
vi.mock("@/lib/api/model-providers", async (orig) => ({
  ...(await orig<typeof import("@/lib/api/model-providers")>()),
  createModelProvider: vi.fn(),
  listModelProviders: vi.fn(),
}))
vi.mock("@/lib/api", async (orig) => ({
  ...(await orig<typeof import("@/lib/api")>()),
  listProviderModels: vi.fn(),
}))
vi.mock("@/lib/platform", async (orig) => ({
  ...(await orig<typeof import("@/lib/platform")>()),
  subscribe: vi.fn(async () => () => {}),
  onTransportReconnect: () => null,
}))
vi.mock("@/hooks/use-acp-agents", () => ({
  useAcpAgents: () => ({
    agents: [
      { agent_type: "claude_code", enabled: true },
      { agent_type: "deepseek", enabled: true },
      { agent_type: "kimi_code", enabled: true },
    ],
    fresh: true,
  }),
}))
vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}))

interface SignInStubProps {
  instance: string
  open: boolean
  onOpenChange: (open: boolean) => void
  onSucceeded?: () => void
}
vi.mock("@/components/agents/sign-in", () => ({
  AgentSignInDialog: ({
    instance,
    open,
    onOpenChange,
    onSucceeded,
  }: SignInStubProps) =>
    open ? (
      <div data-testid="sign-in" data-instance={instance}>
        <button
          type="button"
          onClick={() => {
            onSucceeded?.()
            onOpenChange(false)
          }}
        >
          succeed
        </button>
        <button type="button" onClick={() => onOpenChange(false)}>
          leave
        </button>
      </div>
    ) : null,
}))

const WORK = source("claude_code@work", {
  name: "Work",
  account: "me@work.example",
})
const HOME = source("claude_code@home", {
  name: "Home",
  account: "me@home.example",
})
const ZHIPU = source("claude_code@zhipu", {
  source_type: "provider",
  account_mode: undefined,
  provider: {
    id: 3,
    name: "Zhipu",
    model: JSON.stringify({ main: "glm-5" }),
    billing: "metered",
  },
})

const PROVIDER: ModelProviderInfo = {
  id: 3,
  uid: "u3",
  name: "Zhipu",
  has_key: true,
  key_hint: "a1b2",
  no_key: false,
  endpoints: [
    {
      protocol: "anthropic_messages",
      baseUrl: "https://open.bigmodel.cn/api/anthropic",
    },
  ],
  models: [{ id: "glm-5" }],
  preset_id: null,
  sources: [],
  created_at: "",
  updated_at: "",
}

const onAdded = vi.fn()

/** What the backend has: every read answers this. */
function serve(...kinds: KindSources[]) {
  vi.mocked(listSources).mockResolvedValue(kinds)
}

function Host({ kind, start }: { kind: string; start?: AddStart }) {
  const [open, setOpen] = useState(true)
  return (
    <>
      <AddSourceDialog
        kind={kind}
        open={open}
        onOpenChange={setOpen}
        start={start}
        onAdded={onAdded}
      />
      {open ? null : <p>closed</p>}
    </>
  )
}

function show(start?: AddStart, kind = "claude_code") {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <Host kind={kind} start={start} />
    </NextIntlClientProvider>
  )
}

const press = async (name: string | RegExp) =>
  fireEvent.click(await screen.findByRole("button", { name }))

/** Opens the choice of the provider a key is for. */
async function providers() {
  const choice = await screen.findByRole("combobox", { name: "Provider" })
  await userEvent.click(choice)
  return screen.findAllByRole("option")
}

async function choose(name: RegExp) {
  const offered = await providers()
  const option = offered.find(({ textContent }) => name.test(textContent ?? ""))
  if (!option) throw new Error(`no provider ${name}`)
  await userEvent.click(option)
}

/** Starts a login; its own dialog is shown then. */
async function toSignIn() {
  show("login")
  await press("Sign in")
  expect(await screen.findByTestId("sign-in")).toHaveAttribute(
    "data-instance",
    HOME.id
  )
}

/** Closes the sign-in before it said it was done. */
async function leave(auth: AuthState) {
  vi.mocked(refreshAgentReadiness).mockResolvedValue([ready(HOME.id, { auth })])
  await press("leave")
}

beforeEach(() => {
  resetSourcesForTest()
  vi.clearAllMocks()
  serve(claude([WORK]))
  vi.mocked(addLoginSource).mockResolvedValue({ id: HOME.id })
  vi.mocked(cancelAddSource).mockResolvedValue()
  vi.mocked(finishAddSource).mockResolvedValue()
  vi.mocked(updateSource).mockResolvedValue(HOME)
  vi.mocked(setSourcePolicy).mockResolvedValue()
  vi.mocked(removeSource).mockResolvedValue()
  vi.mocked(listModelProviders).mockResolvedValue([PROVIDER])
  vi.mocked(listProviderModels).mockResolvedValue({
    url: "https://open.bigmodel.cn/api/anthropic/v1/models",
    models: [{ id: "glm-5" }, { id: "glm-5-air" }],
  })
})

afterEach(() => {
  cleanup()
  resetSourcesForTest()
})

describe("a login", () => {
  it("asks whether it may be used by itself, and sets up both ends of that", async () => {
    await toSignIn()
    expect(addLoginSource).toHaveBeenCalledWith({ kind: "claude_code" })
    serve(claude([WORK, HOME]))
    await press("succeed")
    expect(await screen.findByText("“Home” was added")).toBeInTheDocument()
    expect(onAdded).toHaveBeenCalledWith(HOME.id)
    await press("Yes")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(updateSource).toHaveBeenCalledWith(HOME.id, { autoUse: true })
    expect(setSourcePolicy).toHaveBeenCalledWith("claude_code", {
      ...DEFAULT_SOURCE_POLICY,
      when_out: "switch_in_order",
    })
    expect(cancelAddSource).not.toHaveBeenCalled()
  })

  it("leaves nothing behind when it wasn't finished", async () => {
    await toSignIn()
    await leave("signed_out")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(cancelAddSource).toHaveBeenCalledWith(HOME.id)
    expect(onAdded).not.toHaveBeenCalled()
  })

  it("is kept when it went through all the same", async () => {
    await toSignIn()
    serve(claude([WORK, HOME]))
    await leave("signed_in")
    expect(await screen.findByText("“Home” was added")).toBeInTheDocument()
    expect(finishAddSource).toHaveBeenCalledWith(HOME.id)
    expect(cancelAddSource).not.toHaveBeenCalled()
  })

  it("asks when nobody can tell whether it went through", async () => {
    await toSignIn()
    await leave("unknown")
    expect(
      await screen.findByText("Did the sign-in go through?")
    ).toBeInTheDocument()
    serve(claude([WORK, HOME]))
    await press("Keep it")
    expect(await screen.findByText("“Home” was added")).toBeInTheDocument()
    expect(finishAddSource).toHaveBeenCalledWith(HOME.id)
    expect(cancelAddSource).not.toHaveBeenCalled()
  })

  it("is dropped when the user says it didn't", async () => {
    await toSignIn()
    await leave("unknown")
    await press("Don't add it")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(cancelAddSource).toHaveBeenCalledWith(HOME.id)
    expect(finishAddSource).not.toHaveBeenCalled()
  })

  it("is dropped with the page it was started on", async () => {
    await toSignIn()
    cleanup()
    expect(cancelAddSource).toHaveBeenCalledWith(HOME.id)
  })

  const LEFT: {
    how: string
    start?: AddStart
    leaveIt: () => Promise<unknown>
  }[] = [
    { how: "Back", leaveIt: () => press("Back") },
    { how: "closing it", start: "login", leaveIt: () => press("Cancel") },
    { how: "another page", start: "login", leaveIt: async () => cleanup() },
  ]
  it.each(LEFT)(
    "is dropped as soon as it is there when $how came first",
    async ({ start, leaveIt }) => {
      let answer: (added: { id: string }) => void = () => {}
      vi.mocked(addLoginSource).mockReturnValue(
        new Promise((resolve) => {
          answer = resolve
        })
      )
      show(start)
      if (!start) await press(/^Sign in to another account/)
      await press("Sign in")
      await leaveIt()
      expect(cancelAddSource).not.toHaveBeenCalled()
      await act(async () => answer({ id: HOME.id }))
      expect(cancelAddSource).toHaveBeenCalledExactlyOnceWith(HOME.id)
      expect(screen.queryByTestId("sign-in")).toBeNull()
    }
  )

  it("isn't asked about when it is the third one", async () => {
    await toSignIn()
    serve(claude([WORK, ZHIPU, HOME]))
    await press("succeed")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(toast.success).toHaveBeenCalledWith("Added “Home”")
    expect(updateSource).not.toHaveBeenCalled()
  })

  it("says so when the account is in the list already", async () => {
    await toSignIn()
    serve(claude([WORK, { ...HOME, name: undefined, account: WORK.account }]))
    await press("succeed")
    expect(
      await screen.findByText("“Work” is the same account")
    ).toBeInTheDocument()
    expect(onAdded).not.toHaveBeenCalled()
    await press("Don't add it again")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(removeSource).toHaveBeenCalledWith(HOME.id)
    expect(onAdded).toHaveBeenCalledWith(WORK.id)
  })

  it("is all there is to it when it is the first one", async () => {
    serve(claude([]))
    vi.mocked(addLoginSource).mockResolvedValue({ id: "claude_code" })
    show("login")
    // Nothing to share with, and no folder to choose: it starts at once.
    expect(await screen.findByTestId("sign-in")).toHaveAttribute(
      "data-instance",
      "claude_code"
    )
    expect(addLoginSource).toHaveBeenCalledExactlyOnceWith({
      kind: "claude_code",
    })
    const own = source("claude_code", {
      source_type: "own",
      account_mode: undefined,
    })
    serve(claude([own]))
    await press("succeed")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(updateSource).not.toHaveBeenCalled()
    expect(toast.success).toHaveBeenCalledWith("Connected. You can start now.")
  })

  it("says why the first one couldn't be started, and tries again", async () => {
    serve(claude([]))
    vi.mocked(addLoginSource)
      .mockRejectedValueOnce(new Error("disk full"))
      .mockResolvedValue({ id: "claude_code" })
    show("login")
    expect(await screen.findByText("disk full")).toBeInTheDocument()
    await press("Sign in")
    expect(await screen.findByTestId("sign-in")).toBeInTheDocument()
  })
})

describe("a key", () => {
  it("names the model of a service that has none of the agent's own", async () => {
    vi.mocked(addProviderSource).mockResolvedValue([ZHIPU])
    show("key")
    await choose(/^Zhipuopen/)
    const model = await screen.findByRole("textbox", { name: "Model" })
    await waitFor(() => expect(model).toHaveValue("glm-5"))
    expect(screen.getByText(/own models aren't offered/)).toBeInTheDocument()
    fireEvent.change(model, { target: { value: "glm-5-air" } })
    serve(claude([WORK, ZHIPU]))
    await press("Add")
    expect(await screen.findByText("“Zhipu” was added")).toBeInTheDocument()
    expect(addProviderSource).toHaveBeenCalledWith({
      providerId: 3,
      targets: [
        {
          kind: "claude_code",
          protocol: "anthropic_messages",
          model: modelValueFor("claude_code", "glm-5-air"),
        },
      ],
    })

    // It costs money: only used unasked by those who say so.
    expect(screen.getByText(/automatically \(glm-5\)/)).toBeInTheDocument()
    expect(screen.getByText(/^It is paid by use/)).toBeInTheDocument()
    await press("Ask me each time")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(updateSource).toHaveBeenCalledWith(ZHIPU.id, { autoUse: false })
    expect(setSourcePolicy).not.toHaveBeenCalled()
  })

  it("leaves the model to the agent where its own are offered", async () => {
    vi.mocked(listProviderModels).mockResolvedValue({
      url: "",
      models: [{ id: "claude-opus-5" }],
    })
    vi.mocked(addProviderSource).mockResolvedValue([ZHIPU])
    show("provider")
    await choose(/^Zhipuopen/)
    expect(
      await screen.findByText(/asks for its own models/)
    ).toBeInTheDocument()
    await press("Add")
    await waitFor(() =>
      expect(addProviderSource).toHaveBeenCalledWith({
        providerId: 3,
        targets: [{ kind: "claude_code", protocol: "anthropic_messages" }],
      })
    )
  })

  it("is looked at for each agent it is for: the model it needs, and whether it may be used by itself", async () => {
    const provider = { ...PROVIDER, name: "DeepSeek", models: [] }
    vi.mocked(listModelProviders).mockResolvedValue([provider])
    vi.mocked(listProviderModels).mockResolvedValue({
      url: "",
      models: [{ id: "deepseek-v4" }, { id: "deepseek-v4-lite" }],
    })
    const deepseek = (sources: KindSources["sources"]): KindSources => ({
      ...claude(sources),
      kind: "deepseek",
      add: { protocols: ["anthropic_messages"] },
    })
    serve(deepseek([]), claude([WORK]))
    show("provider", "deepseek")
    await choose(/^DeepSeekopen/)
    fireEvent.click(await screen.findByRole("checkbox", { name: /Claude/ }))
    const add = screen.getByRole("button", { name: "Add" })
    await waitFor(() => expect(add).toBeEnabled())

    const mine = source("deepseek@ds", {
      source_type: "provider",
      account_mode: undefined,
      provider: { id: 3, name: "DeepSeek" },
    })
    const model = modelValueFor("claude_code", "deepseek-v4") ?? undefined
    const other = source("claude_code@ds", {
      source_type: "provider",
      account_mode: undefined,
      auto_use: false,
      provider: { id: 3, name: "DeepSeek", model },
    })
    vi.mocked(addProviderSource).mockResolvedValue([mine, other])
    serve(deepseek([mine]), claude([WORK, other]))
    fireEvent.click(add)
    // Claude Code has two now; this agent's is its first.
    expect(await screen.findByText(/second connection of/)).toBeInTheDocument()
    expect(screen.getByText("“DeepSeek” was added")).toBeInTheDocument()
    const named = screen.getAllByRole("listitem")
    expect(named).toHaveLength(1)
    expect(named[0]).toHaveTextContent(/Claude Code.*deepseek-v4$/)
    expect(addProviderSource).toHaveBeenCalledWith({
      providerId: 3,
      targets: [
        { kind: "deepseek", protocol: "anthropic_messages" },
        { kind: "claude_code", protocol: "anthropic_messages", model },
      ],
    })
    await press("Yes")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(updateSource).toHaveBeenCalledExactlyOnceWith(other.id, {
      autoUse: true,
      fallbackModel: "deepseek-v4",
    })
    expect(setSourcePolicy).toHaveBeenCalledExactlyOnceWith("claude_code", {
      ...DEFAULT_SOURCE_POLICY,
      when_out: "switch_in_order",
    })
  })

  it("needs a model for another agent that has to be told one", async () => {
    vi.mocked(listModelProviders).mockResolvedValue([
      { ...PROVIDER, models: [] },
    ])
    vi.mocked(listProviderModels).mockRejectedValue(new Error("no such page"))
    const kimi: KindSources = { ...claude([]), kind: "kimi_code" }
    serve(claude([WORK]), kimi)
    show("provider")
    await choose(/^Zhipuopen/)
    fireEvent.click(await screen.findByRole("checkbox", { name: /Kimi Code/ }))
    // Claude Code could go on without one.
    expect(
      await screen.findByText("Name a model, or go on without one.")
    ).toBeInTheDocument()
    await press("Add")
    expect(
      await screen.findByText(/^Kimi Code's own models aren't offered here/)
    ).toBeInTheDocument()
    expect(addProviderSource).not.toHaveBeenCalled()

    fireEvent.change(screen.getByRole("textbox", { name: "Model" }), {
      target: { value: "kimi-k3" },
    })
    vi.mocked(addProviderSource).mockResolvedValue([ZHIPU])
    serve(claude([WORK, ZHIPU]), kimi)
    await press("Add")
    expect(await screen.findByText("“Zhipu” was added")).toBeInTheDocument()
    const protocol = "anthropic_messages"
    expect(addProviderSource).toHaveBeenCalledExactlyOnceWith({
      providerId: 3,
      targets: [
        {
          kind: "claude_code",
          protocol,
          model: modelValueFor("claude_code", "kimi-k3"),
        },
        { kind: "kimi_code", protocol, model: "kimi-k3" },
      ],
    })
  })

  it("is kept as a new provider, and used, with one press", async () => {
    const made = { ...PROVIDER, id: 9, name: "DeepSeek" }
    vi.mocked(createModelProvider).mockResolvedValue(made)
    vi.mocked(listProviderModels).mockResolvedValue({
      url: "",
      models: [{ id: "deepseek-v4.1" }],
    })
    show("provider")
    const offered = await providers()
    expect(offered[0]).toHaveTextContent(/^Zhipu/)
    expect(offered[offered.length - 1]).toHaveTextContent("Custom")
    expect(screen.queryByText("Add")).toBeNull()

    // One there is, and then a new one after all.
    await userEvent.click(offered[0])
    expect(await screen.findByRole("textbox", { name: "Model" })).toHaveValue(
      "glm-5"
    )
    await choose(/^DeepSeek$/)
    fireEvent.change(await screen.findByLabelText("API Key"), {
      target: { value: "sk-ds" },
    })
    await waitFor(() =>
      expect(screen.getByRole("textbox", { name: "Model" })).toHaveValue(
        "deepseek-v4.1"
      )
    )
    expect(screen.getByText(/saved as a model provider/)).toBeInTheDocument()

    const added = source("claude_code@ds", {
      source_type: "provider",
      account_mode: undefined,
      provider: { id: 9, name: "DeepSeek" },
    })
    vi.mocked(addProviderSource).mockResolvedValue([added])
    serve(claude([WORK, added]))
    await press("Add")
    expect(await screen.findByText("“DeepSeek” was added")).toBeInTheDocument()
    expect(createModelProvider).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ presetId: "deepseek", apiKey: "sk-ds" })
    )
    expect(addProviderSource).toHaveBeenCalledExactlyOnceWith({
      providerId: 9,
      targets: [
        {
          kind: "claude_code",
          protocol: "anthropic_messages",
          model: modelValueFor("claude_code", "deepseek-v4.1"),
        },
      ],
    })
  })

  it("is the vendor's where the agent takes no other", async () => {
    const add = {
      key: { env: "KIMI_API_KEY", extra: ["KIMI_BASE_URL"] },
    }
    serve({ ...claude([]), kind: "kimi_code", add })
    const added = source("kimi_code@key", { key_hint: "9f3e", by_key: true })
    vi.mocked(addKeySource).mockResolvedValue(added)
    show("key", "kimi_code")
    const key = await screen.findByLabelText(/^API key/)
    expect(screen.getByRole("button", { name: "Add" })).toBeDisabled()
    fireEvent.change(key, { target: { value: " sk-1 " } })
    serve({ ...claude([added]), kind: "kimi_code", add })
    await press("Add")
    expect(await screen.findByText("closed")).toBeInTheDocument()
    expect(addKeySource).toHaveBeenCalledWith({
      kind: "kimi_code",
      env: { KIMI_API_KEY: "sk-1" },
    })
  })
})

describe("the ways", () => {
  it("has a login for an agent that keeps one only while it has none", () => {
    const own = source("code_buddy", {
      source_type: "own",
      account_mode: undefined,
    })
    const ways = (more: Partial<KindSources>) =>
      waysOf({
        ...claude([]),
        kind: "code_buddy",
        add: { login: true },
        ...more,
      })
    expect(ways({})).toEqual(["login"])
    // Beside a key, whether that is in the list or not.
    expect(ways({ sources: [{ ...own, by_key: true }] })).toEqual(["login"])
    const key = { type: "variable" as const, name: "CODEBUDDY_API_KEY" }
    expect(ways({ found: [{ which: "own", found_in: key }] })).toEqual([
      "login",
    ])
    expect(ways({ sources: [own] })).toEqual([])
    expect(ways({ found: [{ which: "login" }] })).toEqual([])
  })
})

describe("the other ways", () => {
  it("shows them all where the agent doesn't have the one asked for", async () => {
    show("built_in")
    expect(
      await screen.findByRole("button", { name: /^Sign in to another account/ })
    ).toBeInTheDocument()
    await press(/^Use an API key/)
    // Back is to the ways, since that is where it came from.
    await press("Back")
    expect(
      await screen.findByRole("button", { name: /^Use an API key/ })
    ).toBeInTheDocument()
  })

  it("takes what was found as it is, and says why it can't be", async () => {
    const found = [{ which: "login" as const, account: "me@home.example" }]
    serve(claude([WORK], { found }))
    vi.mocked(addFoundSource).mockRejectedValueOnce(new Error("no such login"))
    vi.mocked(addFoundSource).mockResolvedValue(HOME)
    show()
    await press(/^Use me@home\.example/)
    expect(await screen.findByText("no such login")).toBeInTheDocument()
    serve(claude([WORK, HOME]))
    await press(/^Use me@home\.example/)
    expect(await screen.findByText("“Home” was added")).toBeInTheDocument()
    expect(addFoundSource).toHaveBeenLastCalledWith("claude_code", "login")
  })

  it("asks an agent for its providers again after it failed", async () => {
    vi.mocked(listBuiltInProviders)
      .mockRejectedValueOnce(new Error("no answer in time"))
      .mockResolvedValue([{ id: "zai", label: "zai" }])
    const added = source("pi@zai", {
      source_type: "built_in",
      account_mode: undefined,
      native_provider: "zai",
    })
    vi.mocked(addBuiltInSource).mockResolvedValue(added)
    serve({ ...claude([]), kind: "pi", add: {} })
    show("built_in", "pi")
    expect(await screen.findByText("no answer in time")).toBeInTheDocument()
    await press("Retry")
    // Pi tells no names, only ids.
    const label = nativeProviderLabel("pi", "zai")
    expect(label).not.toBe("zai")
    await press(label)
    await waitFor(() =>
      expect(addBuiltInSource).toHaveBeenCalledWith({
        kind: "pi",
        nativeProvider: "zai",
      })
    )
  })

  it("can be left while an agent is still asked", async () => {
    vi.mocked(listBuiltInProviders).mockReturnValue(new Promise(() => {}))
    serve({ ...claude([]), kind: "pi", add: {} })
    show("built_in", "pi")
    expect(await screen.findByText(/^Asking Pi/)).toBeInTheDocument()
    await press("Cancel")
    expect(await screen.findByText("closed")).toBeInTheDocument()
  })

  it("offers an agent's own providers that aren't in the list yet", async () => {
    const zen = source("open_code@zen", {
      source_type: "built_in",
      account_mode: undefined,
      native_provider: "opencode",
    })
    const openCode = (sources = [zen]): KindSources => ({
      ...claude(sources),
      kind: "open_code",
      add: {},
    })
    serve(openCode())
    vi.mocked(listBuiltInProviders).mockResolvedValue([
      { id: "opencode", label: "OpenCode Zen" },
      { id: "anthropic", label: "Anthropic", account: "me@home.example" },
    ])
    const added = source("open_code@anthropic", {
      source_type: "built_in",
      account_mode: undefined,
      native_provider: "anthropic",
      name: "Anthropic",
    })
    vi.mocked(addBuiltInSource).mockResolvedValue(added)
    show("built_in", "open_code")
    const offered = await screen.findByRole("button", { name: /^Anthropic/ })
    expect(screen.queryByRole("button", { name: /^OpenCode Zen/ })).toBeNull()
    serve(openCode([zen, added]))
    fireEvent.click(offered)
    expect(await screen.findByText("“Anthropic” was added")).toBeInTheDocument()
    // Its id is all that is known of it later.
    expect(addBuiltInSource).toHaveBeenCalledWith({
      kind: "open_code",
      nativeProvider: "anthropic",
      name: "Anthropic",
    })
  })
})
