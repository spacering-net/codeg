// Builds an agent's draft from what the backend reports.

import type { AcpAgentInfo } from "@/lib/types"
import { parseClaudeProviderModel, parseCodexModelConfig } from "@/lib/types"

import type { AgentDraft } from "./agent-draft"
import { envMapToText, patchEnvText } from "./env"
import { extractImportantConfigValues } from "./important-fields"
import { extractGeminiImportantValues } from "./gemini"
import { extractOpenClawImportantValues } from "./openclaw"
import { extractClineImportantValues } from "./cline"
import {
  GROK_DEFAULT_API_BACKEND,
  type GrokAuthMethod,
  inferGrokMode,
} from "./grok"
import { extractOpenCodeConfigValues } from "./opencode"
import {
  type CodexAuthMode,
  inferCodexAuthMode,
  extractCodexImportantValues,
} from "./codex"
import {
  CODEX_SANDBOX_UNSET,
  type CodexApprovalPolicyChoice,
  type CodexSandboxModeChoice,
  CODEX_GRANULAR_DEFAULT,
  type CodexSandboxDraftFields,
  codexSandboxBaselineOf,
} from "./codex-sandbox"
import { claudeSlotsOf } from "./provider-binding"
import { parseHermesConfig } from "./hermes"

export function buildAgentDraft(agent: AcpAgentInfo): AgentDraft {
  const configText =
    typeof agent.config_json === "string" && agent.config_json.trim()
      ? agent.config_json
      : ""
  const hermesValues =
    agent.agent_type === "hermes" ? parseHermesConfig(configText) : null
  const codexAuthJsonText = agent.codex_auth_json ?? ""
  // Exactly what is on disk. The draft used to force
  // `disable_response_storage = true` in here, so every save wrote it back.
  // codex removed that key in 0.30.0 (openai/codex#3212) and sends every
  // request with `store: false`; current codex reports it as unrecognized.
  const codexConfigTomlText = agent.codex_config_toml ?? ""
  const codexSandbox = agent.codex_sandbox_settings ?? null
  // Seeded once, then fingerprinted, so a save can tell a real control change
  // from "untouched, still whatever config.toml says".
  const codexSandboxFields: CodexSandboxDraftFields = {
    // The granular table and the string presets are mutually exclusive upstream,
    // so a present table always wins the selector.
    codexApprovalPolicy: codexSandbox?.granular
      ? "granular"
      : ((codexSandbox?.approval_policy ??
          CODEX_SANDBOX_UNSET) as CodexApprovalPolicyChoice),
    codexGranular: codexSandbox?.granular ?? CODEX_GRANULAR_DEFAULT,
    codexSandboxMode: (codexSandbox?.sandbox_mode ??
      CODEX_SANDBOX_UNSET) as CodexSandboxModeChoice,
    codexWritableRootsText: (
      codexSandbox?.workspace_write.writable_roots ?? []
    ).join("\n"),
    codexNetworkAccess: codexSandbox?.workspace_write.network_access ?? false,
    codexExcludeTmpdirEnvVar:
      codexSandbox?.workspace_write.exclude_tmpdir_env_var ?? false,
    codexExcludeSlashTmp:
      codexSandbox?.workspace_write.exclude_slash_tmp ?? false,
  }
  const grokConfigTomlText = agent.grok_config_toml ?? ""
  const grokPermissionMode = agent.grok_settings?.permission_mode ?? ""
  const grokReasoningEffort =
    agent.grok_settings?.default_reasoning_effort ?? ""
  const important = extractImportantConfigValues(
    agent.agent_type,
    agent.env,
    configText
  )
  const geminiImportant = extractGeminiImportantValues(agent.env, configText)
  const openClawImportant = extractOpenClawImportantValues(
    agent.env,
    configText
  )
  const codexImportant = extractCodexImportantValues(
    codexAuthJsonText,
    codexConfigTomlText
  )
  const openCodeImportant = extractOpenCodeConfigValues(configText)
  const clineImportant = extractClineImportantValues(configText)
  const codexAuthMode: CodexAuthMode =
    agent.agent_type === "codex" && agent.model_provider_id != null
      ? "model_provider"
      : agent.agent_type === "codex"
        ? inferCodexAuthMode(codexAuthJsonText)
        : "api_key"
  const grokAuthMode: GrokAuthMethod =
    agent.agent_type === "grok"
      ? inferGrokMode(
          agent.env,
          Boolean(agent.grok_settings?.custom_model_id?.trim())
        )
      : "api_key"
  const rawEnvText = envMapToText(agent.env)
  // When codex is in official subscription mode, clean up API keys/URLs from env.
  // Grok mirrors this: record the auth-method knob, and in subscription mode
  // strip XAI_API_KEY so the editable env can't override the `grok login`
  // credential (the launch path enforces the same — see apply_grok_env_policy).
  const envText =
    agent.agent_type === "codex" && codexAuthMode === "chatgpt_subscription"
      ? patchEnvText(rawEnvText, {
          OPENAI_API_KEY: "",
          OPENAI_BASE_URL: "",
        })
      : agent.agent_type === "grok"
        ? patchEnvText(rawEnvText, {
            GROK_AUTH_MODE: grokAuthMode,
            ...(grokAuthMode === "subscription" ? { XAI_API_KEY: "" } : {}),
          })
        : rawEnvText
  return {
    enabled: agent.enabled,
    envText,
    systemInstructionsText: agent.system_instructions_content ?? "",
    systemInstructionsBaseline: agent.system_instructions_content ?? "",
    configText,
    apiBaseUrl:
      agent.agent_type === "hermes"
        ? (hermesValues?.baseUrl ?? "")
        : agent.agent_type === "codex"
          ? codexImportant.apiBaseUrl
          : agent.agent_type === "gemini"
            ? geminiImportant.apiBaseUrl
            : important.apiBaseUrl,
    apiKey:
      agent.agent_type === "hermes"
        ? (hermesValues?.apiKey ?? "")
        : agent.agent_type === "codex"
          ? (codexImportant.apiKey ?? "")
          : agent.agent_type === "gemini"
            ? geminiImportant.geminiApiKey || geminiImportant.googleApiKey
            : important.apiKey,
    model:
      agent.agent_type === "hermes"
        ? (hermesValues?.model ?? "")
        : agent.agent_type === "codex"
          ? codexImportant.model
          : agent.agent_type === "gemini"
            ? agent.model_provider_id != null
              ? (agent.model_provider_model ?? "")
              : geminiImportant.model
            : agent.agent_type === "open_code"
              ? openCodeImportant.model
              : important.model,
    claudeAuthMode:
      agent.agent_type === "claude_code" && agent.model_provider_id != null
        ? "model_provider"
        : agent.agent_type === "claude_code" &&
            (important.apiBaseUrl || important.apiKey)
          ? "custom"
          : "official_subscription",
    modelProviderId: agent.model_provider_id ?? null,
    modelProviderProtocol: agent.model_provider_protocol ?? null,
    antigravityBindingModel:
      agent.agent_type === "antigravity"
        ? (agent.model_provider_model ?? null)
        : null,
    providerPickerModels:
      agent.agent_type === "claude_code" && agent.model_provider_id != null
        ? (parseClaudeProviderModel(agent.model_provider_model ?? null)
            .pickerModels ?? [])
        : [],
    geminiAuthMode:
      agent.agent_type === "gemini" && agent.model_provider_id != null
        ? "model_provider"
        : geminiImportant.authMode,
    geminiApiKey: geminiImportant.geminiApiKey,
    googleApiKey: geminiImportant.googleApiKey,
    googleCloudProject: geminiImportant.googleCloudProject,
    googleCloudLocation: geminiImportant.googleCloudLocation,
    googleApplicationCredentials: geminiImportant.googleApplicationCredentials,
    codexAuthMode,
    codexModelProvider: codexImportant.modelProvider,
    codexProviderOptions: codexImportant.providerOptions,
    codexSupportsWebsockets: codexImportant.supportsWebsockets,
    codexDefaultModeRequestUserInput:
      codexImportant.defaultModeRequestUserInput,
    codexSuppressUnstableFeaturesWarning:
      codexImportant.suppressUnstableFeaturesWarning,
    ...codexSandboxFields,
    codexSandboxBaseline: codexSandboxBaselineOf(codexSandboxFields),
    codexSandboxShadowed:
      codexSandbox?.shadowed_by_default_permissions ?? false,
    codexSandboxHasPermissionsTable:
      codexSandbox?.has_permissions_table ?? false,
    // A bound Claude's model fields are its binding's: the native config can
    // lag behind (a hand edit, or a write that did not land), and a save
    // sends these back as the binding.
    ...(agent.agent_type === "claude_code" && agent.model_provider_id != null
      ? claudeSlotsOf(
          parseClaudeProviderModel(agent.model_provider_model ?? null)
        )
      : {
          claudeMainModel: important.claudeMainModel,
          claudeReasoningModel: important.claudeReasoningModel,
          claudeDefaultHaikuModel: important.claudeDefaultHaikuModel,
          claudeDefaultSonnetModel: important.claudeDefaultSonnetModel,
          claudeDefaultOpusModel: important.claudeDefaultOpusModel,
          claudeDefaultFableModel: important.claudeDefaultFableModel,
          claudeCustomModelOption: important.claudeCustomModelOption,
          claudeCustomModelOptionName: important.claudeCustomModelOptionName,
          claudeCustomModelOptionDescription:
            important.claudeCustomModelOptionDescription,
        }),
    claudeSendAttributionHeader: important.claudeSendAttributionHeader,
    claudeDisableNonessentialTraffic:
      important.claudeDisableNonessentialTraffic,
    claudeGatewayDiscovery: important.claudeGatewayDiscovery,
    claudePickerModels: agent.claude_model_picker ?? [],
    claudePickerModelsBaseline: agent.claude_model_picker ?? [],
    codexAuthJsonText,
    codexConfigTomlText,
    codexConfigTomlBaseline: codexConfigTomlText,
    // A bound Codex's list is the binding's own.
    codexModelList: parseCodexModelConfig(
      agent.agent_type === "codex" && agent.model_provider_id != null
        ? (agent.model_provider_model ?? null)
        : (agent.codex_model_catalog ?? null)
    ),
    grokConfigTomlText,
    grokAuthMode,
    grokPermissionMode,
    grokReasoningEffort,
    grokCustomModelId: agent.grok_settings?.custom_model_id ?? "",
    grokCustomBaseUrl: agent.grok_settings?.custom_base_url ?? "",
    grokCustomApiKey: agent.grok_settings?.custom_api_key ?? "",
    grokCustomApiBackend:
      agent.grok_settings?.custom_api_backend ?? GROK_DEFAULT_API_BACKEND,
    grokCustomContextWindow:
      agent.grok_settings?.custom_context_window != null
        ? String(agent.grok_settings.custom_context_window)
        : "",
    grokCustomReasoningEfforts:
      agent.grok_settings?.custom_reasoning_efforts ?? [],
    grokCustomReasoningEffortsBaseline:
      agent.grok_settings?.custom_reasoning_efforts ?? [],
    grokCustomExtraModels: agent.grok_settings?.custom_extra_models ?? [],
    grokCustomExtraModelsBaseline:
      agent.grok_settings?.custom_extra_models ?? [],
    grokAutoCompactThreshold:
      agent.grok_settings?.auto_compact_threshold_percent != null
        ? String(agent.grok_settings.auto_compact_threshold_percent)
        : "",
    openClawGatewayUrl: openClawImportant.gatewayUrl,
    openClawGatewayToken: openClawImportant.gatewayToken,
    openClawSessionKey: openClawImportant.sessionKey,
    clineProvider: clineImportant.provider,
    clineApiKey: clineImportant.apiKey,
    clineModel: clineImportant.model,
    clineBaseUrl: clineImportant.baseUrl,
    clineModels: clineImportant.models,
    hermesProvider: hermesValues?.provider ?? "openrouter",
    hermesConfigYaml: agent.hermes_config_yaml ?? "",
    hermesHome: hermesValues?.hermesHome ?? "",
    hermesSetupCommand: hermesValues?.setupCommand ?? "",
    hermesModelCommand: hermesValues?.modelCommand ?? "",
  }
}
