import { fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi, type Mock } from "vitest"

vi.mock("@/lib/api", () => ({
  acpAntigravityLoginStart: vi.fn(),
  acpAntigravityLoginFinish: vi.fn(),
  acpAntigravityLoginCancel: vi.fn(),
  acpAntigravitySignOut: vi.fn(),
  acpUpdateAgentConfig: vi.fn(),
}))
vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), warning: vi.fn() },
}))

import { toast } from "sonner"

import {
  acpAntigravityLoginCancel,
  acpAntigravityLoginFinish,
  acpAntigravityLoginStart,
  acpAntigravitySignOut,
  acpUpdateAgentConfig,
} from "@/lib/api"
import {
  ANTIGRAVITY_ENV_KEYS,
  ANTIGRAVITY_GATEWAY_ENV_KEYS,
  AntigravityConfigPanel,
  antigravityIncompleteReason,
  antigravityPermissionModeFromEnv,
  buildAntigravityEnv,
  inferAntigravityMethod,
  type AntigravityAuthMethod,
  type AntigravityFormValues,
} from "./antigravity-config-panel"
import {
  antigravityRowFor,
  antigravitySplitVerified,
} from "./antigravity-model-levels"
import type { AcpAgentInfo, ModelProviderInfo } from "@/lib/types"
import enMessages from "@/i18n/messages/en.json"

function values(
  method: AntigravityAuthMethod,
  overrides: Partial<AntigravityFormValues> = {}
): AntigravityFormValues {
  return {
    method,
    permissionMode: "default",
    sandbox: false,
    disableTelemetry: false,
    geminiApiKey: "",
    googleApiKey: "",
    gcpProject: "",
    gcpLocation: "",
    ...overrides,
  }
}

describe("inferAntigravityMethod", () => {
  it("defaults to the browser login and rejects anything unrecognized", () => {
    // The default matters: it is the one path that needs no credential, so a
    // row with nothing recorded still launches with a workable method.
    expect(inferAntigravityMethod({})).toBe("oauth-personal")
    expect(inferAntigravityMethod({ AGY_AUTH_METHOD: "vertex-ai" })).toBe(
      "oauth-personal"
    )
    expect(inferAntigravityMethod({ AGY_AUTH_METHOD: "" })).toBe(
      "oauth-personal"
    )
    expect(inferAntigravityMethod({ AGY_AUTH_METHOD: "agent-platform" })).toBe(
      "agent-platform"
    )
    // Gemini Enterprise is a plan of the one Google sign-in since agy 1.5.29.
    expect(inferAntigravityMethod({ AGY_AUTH_METHOD: "oauth-business" })).toBe(
      "oauth-personal"
    )
  })
})

describe("antigravityPermissionModeFromEnv", () => {
  // 与后端 `antigravity_skip_permissions_enabled` 保持一致：
  // 仅显式 "1"/"true" 启用 Turbo 模式，其余保持默认。
  it("reads the launch knob the way the backend does", () => {
    expect(antigravityPermissionModeFromEnv({})).toBe("default")
    expect(
      antigravityPermissionModeFromEnv({
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      })
    ).toBe("default")
    expect(
      antigravityPermissionModeFromEnv({
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "turbo",
      })
    ).toBe("default")
    expect(
      antigravityPermissionModeFromEnv({
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "1",
      })
    ).toBe("turbo")
    expect(
      antigravityPermissionModeFromEnv({
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: " TRUE ",
      })
    ).toBe("turbo")
  })
})

describe("buildAntigravityEnv", () => {
  it("keeps only the credential the chosen method uses and preserves the rest", () => {
    // Switching away from API-key auth must DELETE the key. Leaving it would
    // authenticate as something the user did not pick.
    const stale = {
      KEEP: "y",
      GEMINI_API_KEY: "old",
      GOOGLE_API_KEY: "older",
      GOOGLE_CLOUD_PROJECT: "p",
      GOOGLE_CLOUD_LOCATION: "global",
    }
    expect(buildAntigravityEnv(stale, values("oauth-personal"))).toEqual({
      KEEP: "y",
      AGY_AUTH_METHOD: "oauth-personal",
      AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      AGY_SANDBOX: "0",
      AGY_DISABLE_TELEMETRY: "0",
    })

    expect(
      buildAntigravityEnv(
        stale,
        values("gemini-api-key", {
          geminiApiKey: "  AIza-new  ",
          permissionMode: "turbo",
        })
      )
    ).toEqual({
      KEEP: "y",
      AGY_AUTH_METHOD: "gemini-api-key",
      AGY_DANGEROUSLY_SKIP_PERMISSIONS: "1",
      AGY_SANDBOX: "0",
      AGY_DISABLE_TELEMETRY: "0",
      GEMINI_API_KEY: "AIza-new",
    })
  })

  it("saves a Gemini Enterprise row as Google sign-in", () => {
    // agy 1.5.29 made Enterprise a plan picked after the one Google sign-in,
    // which reads no GOOGLE_CLOUD_* variable; the next save writes it so.
    const legacy = {
      AGY_AUTH_METHOD: "oauth-business",
      GOOGLE_CLOUD_PROJECT: "acme",
      GOOGLE_CLOUD_LOCATION: "eu",
    }
    expect(
      buildAntigravityEnv(
        legacy,
        values(inferAntigravityMethod(legacy), {
          gcpProject: "acme",
          gcpLocation: "eu",
        })
      )
    ).toEqual({
      AGY_AUTH_METHOD: "oauth-personal",
      AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      AGY_SANDBOX: "0",
      AGY_DISABLE_TELEMETRY: "0",
    })
  })

  it("lets an Agent Platform API key suppress the project and location", () => {
    // Matches the server: when GOOGLE_API_KEY is set its `_vertex_config`
    // suppresses both, so storing all three would keep two values that can
    // never take effect.
    expect(
      buildAntigravityEnv(
        {},
        values("agent-platform", {
          googleApiKey: "AIza-vertex",
          gcpProject: "ignored",
          gcpLocation: "ignored",
        })
      )
    ).toEqual({
      AGY_AUTH_METHOD: "agent-platform",
      AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      AGY_SANDBOX: "0",
      AGY_DISABLE_TELEMETRY: "0",
      GOOGLE_API_KEY: "AIza-vertex",
    })

    expect(
      buildAntigravityEnv(
        {},
        values("agent-platform", { gcpProject: "p", gcpLocation: "us" })
      )
    ).toEqual({
      AGY_AUTH_METHOD: "agent-platform",
      AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      AGY_SANDBOX: "0",
      AGY_DISABLE_TELEMETRY: "0",
      GOOGLE_CLOUD_PROJECT: "p",
      GOOGLE_CLOUD_LOCATION: "us",
    })
  })

  it("writes the sandbox and telemetry switches as explicit 1/0", () => {
    expect(
      buildAntigravityEnv(
        { AGY_SANDBOX: "1", AGY_DISABLE_TELEMETRY: "1" },
        values("oauth-personal", { sandbox: true })
      )
    ).toEqual({
      AGY_AUTH_METHOD: "oauth-personal",
      AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      AGY_SANDBOX: "1",
      AGY_DISABLE_TELEMETRY: "0",
    })
  })

  it("writes a bound provider's gateway, and deletes it without one", () => {
    const stale = {
      AGY_LLM_GATEWAY_URL: "https://old/gemini",
      AGY_LLM_GATEWAY_API_KEY: "sk-old",
    }
    expect(
      buildAntigravityEnv(stale, values("oauth-personal"), {
        url: " https://gw/gemini ",
        apiKey: "sk-gw",
      })
    ).toMatchObject({
      AGY_LLM_GATEWAY_URL: "https://gw/gemini",
      AGY_LLM_GATEWAY_API_KEY: "sk-gw",
    })
    // The URL alone puts a launch on the gateway, so unbinding must drop it.
    const unbound = buildAntigravityEnv(
      stale,
      values("oauth-personal"),
      "clear"
    )
    expect(unbound).not.toHaveProperty("AGY_LLM_GATEWAY_URL")
    expect(unbound).not.toHaveProperty("AGY_LLM_GATEWAY_API_KEY")
    // A bound save leaves the Google settings exactly as stored — a legacy
    // row's key included, with no inferred method written next to it.
    expect(
      buildAntigravityEnv(
        { GEMINI_API_KEY: "AIza-legacy" },
        values("oauth-personal"),
        { url: "https://gw/gemini", apiKey: "sk-gw" }
      )
    ).toEqual({
      GEMINI_API_KEY: "AIza-legacy",
      AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      AGY_SANDBOX: "0",
      AGY_DISABLE_TELEMETRY: "0",
      AGY_LLM_GATEWAY_URL: "https://gw/gemini",
      AGY_LLM_GATEWAY_API_KEY: "sk-gw",
    })
    // With nothing bound, a gateway typed into the raw editor is the user's.
    expect(buildAntigravityEnv(stale, values("oauth-personal"))).toMatchObject(
      stale
    )
  })

  it("writes every key the settings page has to fold into the raw draft", () => {
    // ANTIGRAVITY_ENV_KEYS is what `persistEnv`'s draftEnvPatch iterates; a key
    // this panel writes but that list omits would be silently dropped the next
    // time the enable switch persists the draft wholesale.
    const written = buildAntigravityEnv(
      {},
      values("agent-platform", { gcpProject: "p", gcpLocation: "us" }),
      { url: "https://gw/gemini", apiKey: "sk" }
    )
    for (const key of Object.keys(written)) {
      expect([
        ...ANTIGRAVITY_ENV_KEYS,
        ...ANTIGRAVITY_GATEWAY_ENV_KEYS,
      ]).toContain(key)
    }
  })
})

describe("antigravityIncompleteReason", () => {
  it("mirrors the server's own auth_required rules", () => {
    // Browser login needs nothing — the server opens a browser at session/new.
    expect(antigravityIncompleteReason(values("oauth-personal"))).toBeNull()

    expect(antigravityIncompleteReason(values("gemini-api-key"))).toBe(
      "missingGeminiApiKey"
    )
    expect(
      antigravityIncompleteReason(
        values("gemini-api-key", { geminiApiKey: "AIza" })
      )
    ).toBeNull()

    // Agent Platform: a key OR both a project and a location.
    expect(antigravityIncompleteReason(values("agent-platform"))).toBe(
      "missingAgentPlatformConfig"
    )
    expect(
      antigravityIncompleteReason(values("agent-platform", { gcpProject: "p" }))
    ).toBe("missingAgentPlatformConfig")
    expect(
      antigravityIncompleteReason(
        values("agent-platform", { gcpProject: "p", gcpLocation: "us" })
      )
    ).toBeNull()
    expect(
      antigravityIncompleteReason(
        values("agent-platform", { googleApiKey: "AIza" })
      )
    ).toBeNull()
  })
})

describe("AntigravityConfigPanel", () => {
  const m = enMessages.AcpAgentSettings.antigravity

  type PanelOverrides = {
    env?: Record<string, string>
    /** agy's own settings.json, as the backend read it. */
    settings?: Record<string, unknown>
    modelProviderId?: number | null
    modelProviderModel?: string | null
    providers?: ModelProviderInfo[]
    onSaveEnv?: Mock
    onSaved?: Mock
  }

  function agentOf(overrides?: PanelOverrides): AcpAgentInfo {
    return {
      agent_type: "antigravity",
      enabled: true,
      env: overrides?.env ?? {},
      config_json: overrides?.settings
        ? JSON.stringify(overrides.settings)
        : null,
      config_file_path: "/home/u/.gemini/antigravity-cli/settings.json",
      model_provider_id: overrides?.modelProviderId ?? null,
      model_provider_model: overrides?.modelProviderModel ?? null,
    } as unknown as AcpAgentInfo
  }

  function providerOf(
    id: number,
    name: string,
    modelIds: string[] = []
  ): ModelProviderInfo {
    return {
      id,
      name,
      api_key: `sk-${id}`,
      endpoints: [
        { protocol: "gemini", baseUrl: `https://gw${id}.example/gemini` },
        { protocol: "openai_chat", baseUrl: `https://gw${id}.example/v1` },
      ],
      models: modelIds.map((modelId) => ({ id: modelId })),
    } as unknown as ModelProviderInfo
  }

  function renderPanel(overrides?: PanelOverrides) {
    const onSaveEnv = overrides?.onSaveEnv ?? vi.fn().mockResolvedValue(0)
    const onSaved = overrides?.onSaved ?? vi.fn()
    const tree = (agent: AcpAgentInfo) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <AntigravityConfigPanel
          agent={agent}
          saving={false}
          providers={overrides?.providers ?? []}
          onSaveEnv={onSaveEnv}
          onSaved={onSaved}
        />
      </NextIntlClientProvider>
    )
    const view = render(tree(agentOf(overrides)))
    return {
      onSaveEnv,
      onSaved,
      unmount: view.unmount,
      rerender: (next: PanelOverrides) =>
        view.rerender(tree(agentOf({ ...overrides, ...next }))),
    }
  }

  beforeEach(() => {
    vi.clearAllMocks()
  })

  /** With the AI credits switch untouched, storing the row is the whole
   *  save. */
  it("reports a plain success once the row is stored", async () => {
    const onSaved = vi.fn()
    renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" }, onSaved })
    fireEvent.click(screen.getByRole("button", { name: m.save }))

    await waitFor(() => expect(onSaved).toHaveBeenCalled())
    expect(toast.success).toHaveBeenCalled()
    expect(toast.warning).not.toHaveBeenCalled()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it("shows the browser-login hint and the settings.json path by default", () => {
    renderPanel()
    // The hint has to say a browser opens: that is the whole sign-in flow for
    // this method, and it happens at the first new session rather than here.
    expect(
      screen.getByText(m.methodHints["oauth-personal"])
    ).toBeInTheDocument()
    expect(
      screen.getByText("/home/u/.gemini/antigravity-cli/settings.json")
    ).toBeInTheDocument()
    // Nothing to fill in, so no warning.
    expect(screen.queryByText(m.missingGeminiApiKey)).not.toBeInTheDocument()
  })

  it("warns when the persisted method has no usable credential", () => {
    renderPanel({ env: { AGY_AUTH_METHOD: "gemini-api-key" } })
    expect(screen.getByText(m.missingGeminiApiKey)).toBeInTheDocument()
  })

  it("saves the credential the persisted method uses and drops the others", async () => {
    const onSaveEnv = vi.fn().mockResolvedValue(0)
    const onSaved = vi.fn()
    renderPanel({
      env: {
        AGY_AUTH_METHOD: "gemini-api-key",
        GEMINI_API_KEY: "old",
        GOOGLE_API_KEY: "stale",
        KEEP: "y",
      },
      onSaveEnv,
      onSaved,
    })

    fireEvent.change(screen.getByLabelText(m.geminiApiKeyLabel), {
      target: { value: "AIza-new" },
    })
    fireEvent.click(screen.getByRole("button", { name: m.save }))

    await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
    expect(onSaveEnv).toHaveBeenCalledWith(
      {
        KEEP: "y",
        AGY_AUTH_METHOD: "gemini-api-key",
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
        AGY_SANDBOX: "0",
        AGY_DISABLE_TELEMETRY: "0",
        GEMINI_API_KEY: "AIza-new",
      },
      true,
      null
    )
    await waitFor(() => expect(onSaved).toHaveBeenCalled())
  })

  it("shows the turbo permission hint and persists AGY_DANGEROUSLY_SKIP_PERMISSIONS", async () => {
    const onSaveEnv = vi.fn().mockResolvedValue(0)
    const { rerender } = renderPanel({
      env: {
        AGY_AUTH_METHOD: "oauth-personal",
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "1",
      },
      onSaveEnv,
    })

    expect(screen.getByText(m.permissionModeTurboHint)).toBeInTheDocument()
    fireEvent.click(screen.getByRole("button", { name: m.save }))

    await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
    expect(onSaveEnv).toHaveBeenCalledWith(
      {
        AGY_AUTH_METHOD: "oauth-personal",
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "1",
        AGY_SANDBOX: "0",
        AGY_DISABLE_TELEMETRY: "0",
      },
      true,
      null
    )

    // 未处于编辑态时，持久化行变化会同步刷新权限模式显示
    rerender({
      env: {
        AGY_AUTH_METHOD: "oauth-personal",
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
      },
      onSaveEnv,
    })
    expect(screen.getByText(m.permissionModeDefaultHint)).toBeInTheDocument()
  })

  it("persists the sandbox and telemetry switches", async () => {
    const onSaveEnv = vi.fn().mockResolvedValue(0)
    renderPanel({
      env: { AGY_AUTH_METHOD: "oauth-personal", AGY_SANDBOX: "1" },
      onSaveEnv,
    })

    const sandbox = screen.getByRole("switch", { name: m.sandboxLabel })
    expect(sandbox).toHaveAttribute("data-state", "checked")
    fireEvent.click(sandbox)
    fireEvent.click(screen.getByRole("switch", { name: m.telemetryTitle }))
    fireEvent.click(screen.getByRole("button", { name: m.save }))

    await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
    expect(onSaveEnv).toHaveBeenCalledWith(
      {
        AGY_AUTH_METHOD: "oauth-personal",
        AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
        AGY_SANDBOX: "0",
        AGY_DISABLE_TELEMETRY: "1",
      },
      true,
      null
    )
  })

  it("writes the AI credits switch to agy's own settings, and only that key", async () => {
    vi.mocked(acpUpdateAgentConfig).mockResolvedValue(0)
    const { onSaveEnv, rerender } = renderPanel({
      settings: { model: "Gemini 4 Neon", useG1Credits: true },
    })
    const credits = screen.getByRole("switch", { name: m.aiCreditsLabel })
    expect(credits).toHaveAttribute("data-state", "checked")
    const save = screen.getByRole("button", { name: m.save })

    fireEvent.click(credits)
    fireEvent.click(save)
    await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
    expect(acpUpdateAgentConfig).toHaveBeenCalledTimes(1)
    expect(acpUpdateAgentConfig).toHaveBeenCalledWith("antigravity", {
      config_json: '{"useG1Credits":false}',
    })

    // Turned back on before the page has read the file again.
    await waitFor(() => expect(save).toBeEnabled())
    fireEvent.click(credits)
    fireEvent.click(save)
    await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(2))
    expect(acpUpdateAgentConfig).toHaveBeenLastCalledWith("antigravity", {
      config_json: '{"useG1Credits":true}',
    })

    // Changed elsewhere (the terminal's `agy`): shown, and no write of ours.
    await waitFor(() => expect(save).toBeEnabled())
    rerender({ settings: { useG1Credits: false } })
    await waitFor(() =>
      expect(credits).toHaveAttribute("data-state", "unchecked")
    )
    fireEvent.click(save)
    await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(3))
    expect(acpUpdateAgentConfig).toHaveBeenCalledTimes(2)
  })

  it("saves nothing when agy's settings file refuses the AI credits switch", async () => {
    vi.mocked(acpUpdateAgentConfig).mockRejectedValue({
      code: "acp_error",
      message: "settings.json is not a valid JSON object; fix it first",
    })
    const { onSaveEnv, onSaved } = renderPanel()
    fireEvent.click(screen.getByRole("switch", { name: m.aiCreditsLabel }))
    fireEvent.click(screen.getByRole("button", { name: m.save }))
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        expect.stringContaining("fix it first")
      )
    )
    expect(onSaveEnv).not.toHaveBeenCalled()
    expect(onSaved).not.toHaveBeenCalled()
  })

  it("offers AI credits only for a Google sign-in", () => {
    renderPanel({ env: { AGY_AUTH_METHOD: "gemini-api-key" } })
    expect(
      screen.queryByRole("switch", { name: m.aiCreditsLabel })
    ).not.toBeInTheDocument()
  })

  it("keeps an in-progress edit when the persisted row changes underneath", () => {
    const { rerender } = renderPanel({
      env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: "old" },
    })
    const input = screen.getByLabelText(m.geminiApiKeyLabel)
    fireEvent.change(input, { target: { value: "typing-in-progress" } })

    // The settings page refetches after any save (possibly one from another
    // panel); a re-seed here would throw away what the user is typing.
    rerender({
      env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: "x" },
    })
    expect((input as HTMLInputElement).value).toBe("typing-in-progress")
  })

  it("re-seeds from the persisted row while the form is untouched", () => {
    const { rerender } = renderPanel({
      env: { AGY_AUTH_METHOD: "agent-platform", GOOGLE_CLOUD_PROJECT: "acme" },
    })
    expect(
      (screen.getByLabelText(m.gcpProjectLabel) as HTMLInputElement).value
    ).toBe("acme")

    rerender({
      env: {
        AGY_AUTH_METHOD: "agent-platform",
        GOOGLE_CLOUD_PROJECT: "acme-2",
      },
    })
    expect(
      (screen.getByLabelText(m.gcpProjectLabel) as HTMLInputElement).value
    ).toBe("acme-2")
  })

  /**
   * The headless sign-in. It drives `agy acp --login`, which prints a Google
   * consent link and waits for the code — the only way a server with no
   * desktop ever gets a personal Google sign-in.
   */
  describe("model provider", () => {
    const providers = [
      providerOf(1, "Gateway One"),
      providerOf(2, "Gateway Two"),
    ]

    it("is offered only once there is a provider to pick", () => {
      renderPanel()
      expect(screen.queryByLabelText(m.sourceLabel)).not.toBeInTheDocument()
      renderPanel({ providers })
      expect(screen.getByLabelText(m.sourceLabel)).toBeInTheDocument()
    })

    it("binds the provider's OpenAI Chat endpoint and keeps the Google settings", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      renderPanel({
        env: {
          AGY_AUTH_METHOD: "gemini-api-key",
          GEMINI_API_KEY: "AIza-kept",
          AGY_ACP_DEFAULT_MODEL: " gemini-3.8-flash ",
        },
        modelProviderId: 2,
        providers,
        onSaveEnv,
      })
      // Bound: the Google method and its credential are out of the way.
      expect(screen.getByText("https://gw2.example/v1")).toBeInTheDocument()
      expect(screen.getByText(m.providerHint)).toBeInTheDocument()
      expect(screen.queryByText(m.geminiFormatHint)).not.toBeInTheDocument()
      expect(screen.queryByLabelText(m.methodLabel)).not.toBeInTheDocument()
      expect(screen.queryByText(m.missingGeminiApiKey)).not.toBeInTheDocument()

      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      expect(onSaveEnv).toHaveBeenCalledWith(
        {
          AGY_AUTH_METHOD: "gemini-api-key",
          GEMINI_API_KEY: "AIza-kept",
          AGY_ACP_DEFAULT_MODEL: " gemini-3.8-flash ",
          AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
          AGY_SANDBOX: "0",
          AGY_DISABLE_TELEMETRY: "0",
          AGY_LLM_GATEWAY_URL: "https://gw2.example/v1",
          AGY_LLM_GATEWAY_API_KEY: "sk-2",
        },
        true,
        {
          modelProviderId: 2,
          modelProviderProtocol: "openai_chat",
          modelProviderModel: '{"default":"gemini-3.8-flash"}',
        }
      )
    })

    it("binds the Gemini endpoint when it is picked, with a warning", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      renderPanel({ modelProviderId: 1, providers, onSaveEnv })
      const user = userEvent.setup()
      await user.click(
        screen.getByLabelText(enMessages.ModelProviderSettings.protocol)
      )
      await user.click(
        await screen.findByRole("option", {
          name: enMessages.ModelProviderSettings.protocols.gemini,
        })
      )
      expect(screen.getByText("https://gw1.example/gemini")).toBeInTheDocument()
      expect(screen.getByText(m.geminiFormatHint)).toBeInTheDocument()

      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      const [env, , binding] = onSaveEnv.mock.calls[0]
      expect(env.AGY_LLM_GATEWAY_URL).toBe("https://gw1.example/gemini")
      expect(binding).toMatchObject({
        modelProviderId: 1,
        modelProviderProtocol: "gemini",
      })
    })

    it("declares reasoning levels per model, filling in the ones it knows", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      renderPanel({
        modelProviderId: 3,
        providers: [
          providerOf(3, "Gateway Three", [
            "gemini-4-hydrogen",
            "gemini-3.1-pro-preview",
          ]),
        ],
        onSaveEnv,
      })
      expect(screen.getByText(m.levels.title)).toBeInTheDocument()
      // Antigravity's own catalog gives hydrogen four levels; the other model
      // starts with none.
      const pressed = screen
        .getAllByRole("button", { pressed: true })
        .map((b) => b.textContent)
      expect(pressed).toEqual(["Low", "Medium", "High", "Extra"])
      expect(
        screen.queryByText(m.levels.unverified.split("{id}")[0], {
          exact: false,
        })
      ).not.toBeInTheDocument()

      // A level on a model agy is not known to split warns.
      const maxButtons = screen.getAllByRole("button", { name: "Max" })
      fireEvent.click(maxButtons[1])
      expect(
        screen.getByText(
          m.levels.unverified.split("{id}").join("gemini-3.1-pro-preview")
        )
      ).toBeInTheDocument()

      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      expect(JSON.parse(onSaveEnv.mock.calls[0][2].modelProviderModel)).toEqual(
        {
          models: [
            {
              id: "gemini-4-hydrogen",
              levels: ["low", "medium", "high", "xhigh"],
              defaultLevel: "high",
            },
            {
              id: "gemini-3.1-pro-preview",
              levels: ["max"],
              defaultLevel: "max",
            },
          ],
        }
      )
    })

    it("keeps an emptied list rather than filling it again", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      renderPanel({
        modelProviderId: 3,
        modelProviderModel:
          '{"models":[{"id":"gemini-4-hydrogen","levels":["high"],"defaultLevel":"high"}]}',
        providers: [providerOf(3, "Gateway Three", ["gemini-4-hydrogen"])],
        onSaveEnv,
      })
      fireEvent.click(
        screen.getByRole("button", {
          name: enMessages.ProviderModels.list.remove.replace(
            "{id}",
            "gemini-4-hydrogen"
          ),
        })
      )
      expect(screen.getByText(m.levels.empty)).toBeInTheDocument()
      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      expect(onSaveEnv.mock.calls[0][2].modelProviderModel).toBe(
        '{"models":[]}'
      )
    })

    it("takes the rows from the provider picked, not the one before", async () => {
      renderPanel({
        modelProviderId: 3,
        providers: [
          providerOf(3, "Gateway Three", ["gemini-4-hydrogen"]),
          providerOf(4, "Gateway Four", ["gemini-3.8-flash"]),
        ],
      })
      expect(screen.getByText("gemini-4-hydrogen")).toBeInTheDocument()
      const user = userEvent.setup()
      await user.click(
        screen.getByLabelText(enMessages.AcpAgentSettings.selectModelProvider)
      )
      await user.click(
        await screen.findByRole("option", { name: "Gateway Four" })
      )
      expect(screen.getByText("gemini-3.8-flash")).toBeInTheDocument()
      expect(screen.queryByText("gemini-4-hydrogen")).not.toBeInTheDocument()
    })

    it("does not carry the bound provider's rows to the one it falls back to", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      // Bound to provider 7, which (after an import, say) no longer serves a
      // format Antigravity talks, so the panel shows provider 3 instead.
      renderPanel({
        env: { AGY_ACP_DEFAULT_MODEL: "only-on-seven" },
        modelProviderId: 7,
        modelProviderModel:
          '{"default":"only-on-seven","models":[{"id":"only-on-seven","levels":["high"],"defaultLevel":"high"}]}',
        providers: [providerOf(3, "Gateway Three", ["gemini-3.8-flash"])],
        onSaveEnv,
      })
      expect(screen.queryByText("only-on-seven")).not.toBeInTheDocument()
      expect(screen.getByText("gemini-3.8-flash")).toBeInTheDocument()
      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      // Nor its default model, which would lead the new provider's list.
      expect(onSaveEnv.mock.calls[0][0]).not.toHaveProperty(
        "AGY_ACP_DEFAULT_MODEL"
      )
      expect(JSON.parse(onSaveEnv.mock.calls[0][2].modelProviderModel)).toEqual(
        {
          models: [
            {
              id: "gemini-3.8-flash",
              levels: ["low", "medium", "high"],
              defaultLevel: "high",
            },
          ],
        }
      )
    })

    // Levels are filled in only where agy is known to send them right.
    it("knows levels only for models agy splits", () => {
      for (const [id, levels] of [
        ["gemini-4-neon", ["low", "medium", "high", "xhigh"]],
        ["gemini-4-carbon", ["low", "medium", "high"]],
        ["gemini-3.6-flash", ["low", "medium", "high"]],
      ] as const) {
        expect(antigravityRowFor(id)).toEqual({
          id,
          levels,
          defaultLevel: "high",
        })
        expect(antigravitySplitVerified(id)).toBe(true)
      }
      expect(antigravityRowFor("gemini-3.1-pro")).toEqual({
        id: "gemini-3.1-pro",
      })
    })

    it("keeps a default the new provider's list holds, even as a level variant", async () => {
      // Provider 3's catalog fills gemini-3.8-flash with low/medium/high, so
      // the list holds gemini-3.8-flash-low; and a provider whose rows have no
      // level makes no list at all, so any default stands.
      for (const [modelIds, defaultModel] of [
        [["gemini-3.8-flash"], "gemini-3.8-flash-low"],
        [["plain-model"], "only-on-seven"],
      ] as const) {
        const onSaveEnv = vi.fn().mockResolvedValue(0)
        const view = renderPanel({
          env: { AGY_ACP_DEFAULT_MODEL: defaultModel },
          modelProviderId: 7,
          providers: [providerOf(3, "Gateway Three", [...modelIds])],
          onSaveEnv,
        })
        fireEvent.click(screen.getByRole("button", { name: m.save }))
        await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
        expect(onSaveEnv.mock.calls[0][0].AGY_ACP_DEFAULT_MODEL).toBe(
          defaultModel
        )
        view.unmount()
      }
    })

    it("keeps a default model on the same provider even without a row", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      renderPanel({
        env: { AGY_ACP_DEFAULT_MODEL: "gemini-3.8-flash" },
        modelProviderId: 3,
        modelProviderModel:
          '{"models":[{"id":"gemini-4-hydrogen","levels":["high"],"defaultLevel":"high"}]}',
        providers: [providerOf(3, "Gateway Three")],
        onSaveEnv,
      })
      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      expect(onSaveEnv.mock.calls[0][0].AGY_ACP_DEFAULT_MODEL).toBe(
        "gemini-3.8-flash"
      )
      expect(
        JSON.parse(onSaveEnv.mock.calls[0][2].modelProviderModel).default
      ).toBe("gemini-3.8-flash")
    })

    it("shows the stored rows once the provider list arrives", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      const agent = {
        ...agentOf(),
        model_provider_id: 3,
        model_provider_model:
          '{"models":[{"id":"kept","levels":["low"],"defaultLevel":"low"}]}',
      } as AcpAgentInfo
      const tree = (providers: ModelProviderInfo[]) => (
        <NextIntlClientProvider locale="en" messages={enMessages}>
          <AntigravityConfigPanel
            agent={agent}
            saving={false}
            providers={providers}
            onSaveEnv={onSaveEnv}
            onSaved={vi.fn()}
          />
        </NextIntlClientProvider>
      )
      const view = render(tree([]))
      view.rerender(tree([providerOf(3, "Gateway Three", ["other"])]))
      expect(screen.getByText("kept")).toBeInTheDocument()
      expect(screen.queryByText("other")).not.toBeInTheDocument()
      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      expect(onSaveEnv.mock.calls[0][2].modelProviderModel).toBe(
        '{"models":[{"id":"kept","levels":["low"],"defaultLevel":"low"}]}'
      )
    })

    it("keeps the stored levels over the provider's models", () => {
      renderPanel({
        modelProviderId: 3,
        modelProviderModel:
          '{"models":[{"id":"only-this","levels":["low"],"defaultLevel":"low"}]}',
        providers: [providerOf(3, "Gateway Three", ["gemini-4-hydrogen"])],
      })
      expect(screen.getByText("only-this")).toBeInTheDocument()
      expect(screen.queryByText("gemini-4-hydrogen")).not.toBeInTheDocument()
    })

    it("unbinds and drops the gateway when Google is picked again", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      renderPanel({
        env: {
          AGY_AUTH_METHOD: "oauth-personal",
          AGY_LLM_GATEWAY_URL: "https://gw1.example/gemini",
          AGY_LLM_GATEWAY_API_KEY: "sk-1",
        },
        modelProviderId: 1,
        providers,
        onSaveEnv,
      })
      const user = userEvent.setup()
      await user.click(screen.getByLabelText(m.sourceLabel))
      await user.click(
        await screen.findByRole("option", { name: m.sourceGoogle })
      )
      expect(screen.getByLabelText(m.methodLabel)).toBeInTheDocument()

      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      expect(onSaveEnv).toHaveBeenCalledWith(
        {
          AGY_AUTH_METHOD: "oauth-personal",
          AGY_DANGEROUSLY_SKIP_PERMISSIONS: "0",
          AGY_SANDBOX: "0",
          AGY_DISABLE_TELEMETRY: "0",
        },
        true,
        null
      )
    })

    it("keeps a hand-set gateway when nothing is bound", async () => {
      const onSaveEnv = vi.fn().mockResolvedValue(0)
      const env = {
        AGY_AUTH_METHOD: "oauth-personal",
        AGY_LLM_GATEWAY_URL: "https://manual.example/gemini",
        AGY_LLM_GATEWAY_API_KEY: "sk-manual",
      }
      renderPanel({ env, onSaveEnv })
      fireEvent.click(screen.getByRole("button", { name: m.save }))
      await waitFor(() => expect(onSaveEnv).toHaveBeenCalledTimes(1))
      expect(onSaveEnv.mock.calls[0][0]).toMatchObject(env)
      expect(onSaveEnv.mock.calls[0][2]).toBeNull()
    })

    it("cannot save a provider binding with no provider to bind", () => {
      // Bound to a provider that no longer serves Gemini: nothing to pick.
      renderPanel({ modelProviderId: 9 })
      expect(
        screen.getByText(enMessages.AcpAgentSettings.noModelProviderAvailable)
      ).toBeInTheDocument()
      expect(screen.getByRole("button", { name: m.save })).toBeDisabled()
    })
  })

  describe("browser-free sign-in", () => {
    const h = m.headless
    const started = {
      handle: "handle-1",
      authUrl: "https://accounts.google.com/o/oauth2/v2/auth?state=s1",
      redirectUri: "http://127.0.0.1:54926/",
      methodId: "oauth-personal",
      expiresInSecs: 300,
    } as const

    beforeEach(() => {
      vi.mocked(acpAntigravityLoginStart).mockResolvedValue(started)
      vi.mocked(acpAntigravityLoginCancel).mockResolvedValue(undefined)
    })

    it("offers itself only for the methods that open a browser", () => {
      const { rerender } = renderPanel({
        env: { AGY_AUTH_METHOD: "oauth-personal" },
      })
      expect(screen.getByText(h.title)).toBeInTheDocument()

      // The API-key methods read their credential straight from the
      // environment, so there is no browser step to work around.
      rerender({
        env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: "AIza" },
      })
      expect(screen.queryByText(h.title)).not.toBeInTheDocument()
    })

    /** A row saved while the panel offered Gemini Enterprise is Google
     *  sign-in since agy 1.5.29, so it gets the same sign-in. */
    it("is offered for a row saved as Gemini Enterprise", () => {
      renderPanel({
        env: {
          AGY_AUTH_METHOD: "oauth-business",
          GOOGLE_CLOUD_PROJECT: "acme",
          GOOGLE_CLOUD_LOCATION: "eu",
        },
      })
      expect(screen.getByText(h.title)).toBeInTheDocument()
      expect(screen.getByRole("button", { name: h.start })).toBeEnabled()
    })

    it("shows the link and the dead-end address it will redirect to", async () => {
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      await waitFor(() =>
        expect(acpAntigravityLoginStart).toHaveBeenCalledWith("oauth-personal")
      )
      expect(await screen.findByText(started.authUrl)).toBeInTheDocument()
      // Naming the unreachable address is the point: without it the browser's
      // "cannot connect" page reads as a broken login rather than step two.
      expect(
        screen.getByText(new RegExp(started.redirectUri.replace(/\//g, "\\/")))
      ).toBeInTheDocument()
    })

    it("hands the pasted address back with the handle it was issued for", async () => {
      vi.mocked(acpAntigravityLoginFinish).mockResolvedValue({
        signedIn: true,
        message: null,
        retryable: false,
      })
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      const input = await screen.findByPlaceholderText(
        `${started.redirectUri}?state=...&code=...`
      )
      const pasted = `${started.redirectUri}?state=s1&code=4%2F0AVGz`
      fireEvent.change(input, { target: { value: pasted } })
      fireEvent.click(screen.getByRole("button", { name: h.complete }))

      await waitFor(() =>
        expect(acpAntigravityLoginFinish).toHaveBeenCalledWith(
          "handle-1",
          pasted
        )
      )
      expect(await screen.findByText(h.signedIn)).toBeInTheDocument()
      expect(toast.success).toHaveBeenCalled()
    })

    /** A refusal has to carry the agent's own words: "onboarding failed",
     *  "ineligible user" and "that link was for an earlier attempt" need
     *  completely different responses from the user. */
    it("keeps the agent's reason on screen when the sign-in is refused", async () => {
      vi.mocked(acpAntigravityLoginFinish).mockResolvedValue({
        signedIn: false,
        message: "Onboarding failed: ineligible user",
        retryable: false,
      })
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      const input = await screen.findByPlaceholderText(
        `${started.redirectUri}?state=...&code=...`
      )
      fireEvent.change(input, { target: { value: "4/0AVGz" } })
      fireEvent.click(screen.getByRole("button", { name: h.complete }))

      expect(await screen.findByText(h.failed)).toBeInTheDocument()
      expect(
        screen.getByText("Onboarding failed: ineligible user")
      ).toBeInTheDocument()
      expect(toast.success).not.toHaveBeenCalled()
    })

    /** Nothing to send yet, and an empty submit would spend the one-shot
     *  listener on a request that cannot carry a code. */
    it("will not submit an empty paste", async () => {
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      expect(
        await screen.findByRole("button", { name: h.complete })
      ).toBeDisabled()
      expect(acpAntigravityLoginFinish).not.toHaveBeenCalled()
    })

    /** Abandoning has to reach the backend: the agent process is holding a
     *  listener open and would otherwise sit there for the full five minutes. */
    it("tells the backend when the user gives up", async () => {
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      fireEvent.click(await screen.findByRole("button", { name: h.cancel }))

      await waitFor(() =>
        expect(acpAntigravityLoginCancel).toHaveBeenCalledWith("handle-1")
      )
      expect(screen.queryByText(started.authUrl)).not.toBeInTheDocument()
      expect(screen.getByRole("button", { name: h.start })).toBeInTheDocument()
    })

    /** The pending attempt belongs to the method it was started for. Switching
     *  away must not silently leave that agent process blocked on its listener
     *  for the rest of the five minutes. */
    it("abandons a pending sign-in when the method changes", async () => {
      const { rerender } = renderPanel({
        env: { AGY_AUTH_METHOD: "oauth-personal" },
      })
      fireEvent.click(screen.getByRole("button", { name: h.start }))
      await screen.findByText(started.authUrl)

      // The form is untouched, so the panel re-seeds from the persisted row —
      // the same path a save in another window takes.
      rerender({
        env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: "AIza" },
      })

      await waitFor(() =>
        expect(acpAntigravityLoginCancel).toHaveBeenCalledWith("handle-1")
      )
      expect(screen.queryByText(started.authUrl)).not.toBeInTheDocument()
    })

    /** The listener answers one request. Once codeg has sent it, the link on
     *  screen is spent — offering the paste box again would only produce a
     *  second, unexplainable failure. */
    it("retires the link once the redirect has gone out", async () => {
      vi.mocked(acpAntigravityLoginFinish).mockResolvedValue({
        signedIn: false,
        message: "Onboarding failed: ineligible user",
        retryable: false,
      })
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      const input = await screen.findByPlaceholderText(
        `${started.redirectUri}?state=...&code=...`
      )
      fireEvent.change(input, { target: { value: "4/0AVGz" } })
      fireEvent.click(screen.getByRole("button", { name: h.complete }))

      expect(await screen.findByText(h.failed)).toBeInTheDocument()
      expect(screen.queryByText(started.authUrl)).not.toBeInTheDocument()
      expect(screen.getByRole("button", { name: h.start })).toBeInTheDocument()
    })

    /**
     * The opposite case, and the reason `retryable` exists: codeg rejected the
     * paste on its own, so the agent never saw it. The consent the user already
     * gave in their browser is still good and only the paste needs fixing —
     * sending them back through Google would be gratuitous.
     */
    it("keeps the link usable when codeg rejected the paste itself", async () => {
      vi.mocked(acpAntigravityLoginFinish).mockResolvedValue({
        signedIn: false,
        message: "No authorization code found.",
        retryable: true,
      })
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      const input = await screen.findByPlaceholderText(
        `${started.redirectUri}?state=...&code=...`
      )
      fireEvent.change(input, { target: { value: "not-a-redirect" } })
      fireEvent.click(screen.getByRole("button", { name: h.complete }))

      expect(await screen.findByText(h.failed)).toBeInTheDocument()
      expect(screen.getByText(started.authUrl)).toBeInTheDocument()
      expect((input as HTMLInputElement).value).toBe("not-a-redirect")
      expect(
        screen.getByRole("button", { name: h.complete })
      ).toBeInTheDocument()
    })

    /**
     * `start` can be in flight for a minute or more — the backend spawns the
     * agent and waits for it to print a link. Until it resolves, the handle
     * exists only inside that promise, so neither cleanup effect can see it: a
     * panel that closes first would leave the child sitting on a loopback
     * listener for Antigravity's full five minutes.
     */
    it("cancels a sign-in that lands after the panel is gone", async () => {
      let resolveStart: (value: typeof started) => void = () => {}
      vi.mocked(acpAntigravityLoginStart).mockReturnValue(
        new Promise((resolve) => {
          resolveStart = resolve
        })
      )
      const { unmount } = renderPanel({
        env: { AGY_AUTH_METHOD: "oauth-personal" },
      })
      fireEvent.click(screen.getByRole("button", { name: h.start }))
      await waitFor(() => expect(acpAntigravityLoginStart).toHaveBeenCalled())

      unmount()
      resolveStart(started)

      await waitFor(() =>
        expect(acpAntigravityLoginCancel).toHaveBeenCalledWith("handle-1")
      )
    })

    /** Same race, but the panel is still open: showing the link would offer a
     *  sign-in for the OLD method while the form reads the new one. */
    it("discards a sign-in that lands after the method changed", async () => {
      let resolveStart: (value: typeof started) => void = () => {}
      vi.mocked(acpAntigravityLoginStart).mockReturnValue(
        new Promise((resolve) => {
          resolveStart = resolve
        })
      )
      const { rerender } = renderPanel({
        env: { AGY_AUTH_METHOD: "oauth-personal" },
      })
      fireEvent.click(screen.getByRole("button", { name: h.start }))
      await waitFor(() => expect(acpAntigravityLoginStart).toHaveBeenCalled())

      rerender({
        env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: "AIza" },
      })
      resolveStart(started)

      await waitFor(() =>
        expect(acpAntigravityLoginCancel).toHaveBeenCalledWith("handle-1")
      )
      expect(screen.queryByText(started.authUrl)).not.toBeInTheDocument()
    })

    /**
     * The web transport throws the backend's `{code, message}` JSON verbatim —
     * it is not an `Error`. `String(e)` on that renders "[object Object]", and
     * it does so in SERVER mode, which is the only deployment this section
     * exists for. Every actionable message would be lost exactly where it is
     * needed most, so the wire shape is what the test uses.
     */
    it("shows the backend's message when the transport throws its JSON", async () => {
      vi.mocked(acpAntigravityLoginStart).mockRejectedValue({
        code: "sdk_not_installed",
        message: "Google Antigravity is not installed.",
      })
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      await waitFor(() => expect(toast.error).toHaveBeenCalled())
      const shown = String(vi.mocked(toast.error).mock.calls[0]?.[0])
      expect(shown).toContain("Google Antigravity is not installed.")
      expect(shown).not.toContain("[object Object]")
    })

    it("does the same for a failure to complete", async () => {
      vi.mocked(acpAntigravityLoginFinish).mockRejectedValue({
        code: "network_error",
        message: "no sign-in is waiting; start a new one",
      })
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))
      const input = await screen.findByPlaceholderText(
        `${started.redirectUri}?state=...&code=...`
      )
      fireEvent.change(input, { target: { value: "4/0AVGz" } })
      fireEvent.click(screen.getByRole("button", { name: h.complete }))

      expect(
        await screen.findByText("no sign-in is waiting; start a new one")
      ).toBeInTheDocument()
      expect(screen.queryByText("[object Object]")).not.toBeInTheDocument()
    })

    /**
     * The sharpest form of "the sign-in uses the STORED row". Switching to
     * personal OAuth needs no credential, so a field-only check passes it — and
     * the sign-in then genuinely succeeds. But the next launch reads the OLD
     * method from the database and scrubs this method's credentials on the
     * way, so the user is told they were signed in and then cannot start a
     * session.
     */
    it("waits for a save when the method itself is unsaved", () => {
      renderPanel({
        env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: "AIza" },
      })
      // Switch to the browser login without saving.
      fireEvent.click(screen.getByLabelText(m.methodLabel))
      fireEvent.click(
        screen.getByRole("option", { name: m.methods["oauth-personal"] })
      )

      expect(screen.getByText(h.title)).toBeInTheDocument()
      expect(screen.getByText(h.saveFirst)).toBeInTheDocument()
      expect(screen.getByRole("button", { name: h.start })).toBeDisabled()
    })

    it("surfaces a failure to even start", async () => {
      vi.mocked(acpAntigravityLoginStart).mockRejectedValue(
        new Error("Google Antigravity is not installed.")
      )
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: h.start }))

      await waitFor(() => expect(toast.error).toHaveBeenCalled())
      expect(String(vi.mocked(toast.error).mock.calls[0]?.[0])).toContain(
        "Google Antigravity is not installed."
      )
      // Still offering to try again, not stuck in a spinner. The toast goes up
      // before the render that releases the button.
      await waitFor(() =>
        expect(screen.getByRole("button", { name: h.start })).toBeEnabled()
      )
    })
  })

  /**
   * The escape hatch from a wrong account.
   *
   * Antigravity refreshes its cached credential by itself, so once one exists
   * every session silently reuses that account — the first Google account a
   * user picks is the last one they get, through reinstalls alike.
   */
  describe("sign-out", () => {
    const s = m.signOut

    beforeEach(() => {
      vi.mocked(acpAntigravitySignOut).mockResolvedValue(undefined)
    })

    it("offers itself only for the methods with a credential to discard", () => {
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      expect(screen.getByRole("button", { name: s.action })).toBeInTheDocument()

      // An API-key method reads its credential from the environment on every
      // request, so there is nothing stored to sign out of.
      fireEvent.click(screen.getByLabelText(m.methodLabel))
      fireEvent.click(
        screen.getByRole("option", { name: m.methods["gemini-api-key"] })
      )
      expect(screen.queryByRole("button", { name: s.action })).toBeNull()
    })

    it("clears the credential and says another account can be picked", async () => {
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: s.action }))

      await waitFor(() => expect(acpAntigravitySignOut).toHaveBeenCalled())
      expect(toast.success).toHaveBeenCalledWith(s.done)
    })

    /** The sign-in waits for Google sign-in to be saved, since the backend
     *  signs in with the stored row; signing out needs nothing saved first. */
    it("stays available while the chosen method is not saved yet", () => {
      renderPanel({
        env: { AGY_AUTH_METHOD: "gemini-api-key", GEMINI_API_KEY: "AIza" },
      })
      fireEvent.click(screen.getByLabelText(m.methodLabel))
      fireEvent.click(
        screen.getByRole("option", { name: m.methods["oauth-personal"] })
      )
      expect(
        screen.getByRole("button", { name: m.headless.start })
      ).toBeDisabled()
      expect(screen.getByRole("button", { name: s.action })).toBeEnabled()
    })

    it("shows the backend's message when the transport throws its JSON", async () => {
      vi.mocked(acpAntigravitySignOut).mockRejectedValue({
        code: "AcpError",
        message: "Google Antigravity is not installed.",
      })
      renderPanel({ env: { AGY_AUTH_METHOD: "oauth-personal" } })
      fireEvent.click(screen.getByRole("button", { name: s.action }))

      await waitFor(() => expect(toast.error).toHaveBeenCalled())
      expect(String(vi.mocked(toast.error).mock.calls[0]?.[0])).toContain(
        "Google Antigravity is not installed."
      )
      // The toast goes up before the render that releases the button.
      await waitFor(() =>
        expect(screen.getByRole("button", { name: s.action })).toBeEnabled()
      )
    })
  })
})
