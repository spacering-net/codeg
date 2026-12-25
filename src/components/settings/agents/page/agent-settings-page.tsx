"use client"

// The agents settings page: holds all its state, calls `renderLayout`.

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react"
import { useLocale, useTranslations } from "next-intl"
import { useImeGuard } from "@/hooks/use-ime-guard"
import { useSearchParams } from "next/navigation"
import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  Eye,
  EyeOff,
  FileText,
  Loader2,
  Minus,
  PackagePlus,
  Pencil,
  Plug,
  Plus,
  Puzzle,
  RefreshCw,
  Save,
  Sparkles,
  Stethoscope,
  Trash2,
  Undo2,
  Wrench,
} from "lucide-react"
import { isDesktop, openUrl } from "@/lib/platform"
import { getActiveRemoteConnectionId } from "@/lib/transport"
import { toast } from "sonner"
import {
  customAgentId,
  isCustomAgentType,
  setCustomAgentDisplay,
} from "@/lib/custom-agents"
import { AgentIcon } from "@/components/agent-icon"
import { AddCustomAgentDialog } from "@/components/settings/add-custom-agent-dialog"
import { ReadinessRow, instanceKind } from "@/components/agents/readiness-row"
import { AgentSignInDialog } from "@/components/agents/sign-in"
import {
  AgentPanelCard,
  AgentPanelGroup,
} from "@/components/settings/agent-panel-layout"
import { AgentAccountsSection } from "@/components/settings/agents/accounts"
import {
  AgentSettingsLayout,
  agentListItem,
  readsTurnedOn,
  type AgentListStatus,
  type AgentSettingsParts,
} from "@/components/settings/agents/agent-settings-parts"
import { renderAgentSettingsSplitLayout } from "@/components/settings/agents/agent-settings-split-layout"
import { useAgentFixDialogs } from "@/components/settings/agents/install"
import { AgentTrustSection } from "@/components/settings/agents/sections/trust"
import { CustomAgentMcpToggle } from "@/components/settings/custom-agent-mcp-toggle"
import { CustomAgentSkillsToggle } from "@/components/settings/custom-agent-skills-toggle"
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { Input } from "@/components/ui/input"
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import { Switch } from "@/components/ui/switch"
import { Textarea } from "@/components/ui/textarea"
import { cn, copyTextToClipboard, randomUUID } from "@/lib/utils"
import {
  formatAgentInstanceId,
  type AgentInstanceId,
  type ReadinessFix,
} from "@/lib/agent-contract"
import {
  acpClearBinaryCache,
  acpDetectAgentLocalVersion,
  acpDownloadAgentBinary,
  acpFetchAgentLatestRelease,
  acpUpdateSystemAgent,
  acpInstallUvTool,
  acpGetAgentStatus,
  acpListAgents,
  acpPreflight,
  acpPrepareNpxAgent,
  acpReorderAgents,
  acpDeleteCustomAgent,
  acpUninstallAgent,
  acpUpdateAgentConfig,
  acpUpdateClaudeModelPicker,
  acpUpdateAgentEnv,
  type ProviderBindingArgs,
  acpUpdateHermesConfig,
  acpRevealHermesHome,
  acpOpenHermesSetupTerminal,
  codexPollDeviceCode,
  codexRequestDeviceCode,
  listModelProviders,
  opencodeConnectKey,
  opencodeDisconnectProvider,
  opencodeListIntegrations,
  opencodeProviderCatalog,
} from "@/lib/api"
import type {
  AcpAgentInfo,
  AgentLatestRelease,
  AgentType,
  CheckStatus,
  CodexSandboxStructuredConfig,
  GrokStructuredConfig,
  ModelProviderInfo,
  OpenCodeCatalogProvider,
  OpenCodeCredentialChange,
  OpenCodeIntegration,
} from "@/lib/types"
import {
  HERMES_PROVIDERS,
  serializeCodexModelConfig,
  type CodexModelConfig,
} from "@/lib/types"
import { CodexModelListEditor } from "@/components/settings/codex-model-list-editor"
import {
  compatibleProviders,
  effectiveProtocol,
  endpointUrl,
  modelsProtocolOf,
  sharedProtocols,
} from "@/lib/provider-binding"
import {
  CodexSavePreview,
  type CodexCatalogEndpoint,
} from "@/components/settings/codex-catalog-source"
import {
  describeCodexSaveError,
  type CodexCatalogTranslator,
} from "@/lib/codex-catalog-error"
import {
  OpenCodeConnectDialog,
  OpenCodeCustomProviderDialog,
  type OpenCodeConnectRequest,
} from "@/components/settings/opencode-connect-dialog"
import { OpenCodeBehaviorSection } from "@/components/settings/opencode-behavior-section"
import { OpenCodePermissionsSection } from "@/components/settings/opencode-permissions-section"
import { AgentDiagnosticsDialog } from "@/components/settings/agent-diagnostics-dialog"
import {
  applyCustomProvider,
  buildConnectedModelOptions,
  buildConnectedProviders,
  openCodeModelsProtocol,
  providerBlockForEdit,
  providerBlockModels,
  removeProviderFromConfig,
  setMainModel,
  setProviderBlockBaseUrl,
  setProviderBlockName,
  setProviderBlockNpm,
  setProviderEnabled,
  setSmallModel,
  setWellKnownBaseUrl,
  type CustomProviderInput,
} from "@/lib/opencode-connect"
import { parseJsoncObject } from "@/lib/jsonc-edit"
import { openWelcomePage } from "@/lib/api/onboarding"
import { toErrorMessage } from "@/lib/app-error"
import {
  getInstallErrorHintKey,
  isInstallCancelled,
} from "@/lib/agent-install-error"
import { useMobileUi } from "@/contexts/mobile-ui-context"
import { useAgentInstallStream } from "@/hooks/use-agent-install-stream"
import { useProviderModels } from "@/hooks/use-provider-models"
import {
  ModelIdInputWithFetch,
  ModelIdListField,
  ProviderModelsPicker,
} from "@/components/settings/provider-models"
import { OpencodePluginsModal } from "@/components/settings/opencode-plugins-modal"
import {
  ANTIGRAVITY_ENV_KEYS,
  ANTIGRAVITY_GATEWAY_ENV_KEYS,
  AntigravityConfigPanel,
} from "@/components/settings/antigravity-config-panel"
import { KiroConfigPanel } from "@/components/settings/kiro-config-panel"
import {
  TRAE_HOST_ENV,
  TRAE_PAT_ENV,
  TraeConfigPanel,
} from "@/components/settings/trae-config-panel"
import {
  COMMAND_CODE_API_KEY_ENV,
  CommandCodeConfigPanel,
} from "@/components/settings/command-code-config-panel"
import { CodeBuddyConfigPanel } from "@/components/settings/codebuddy-config-panel"
import { CursorConfigPanel } from "@/components/settings/cursor-config-panel"
import {
  DEEPSEEK_LEGACY_BASE_URL,
  DeepSeekConfigPanel,
} from "@/components/settings/deepseek-config-panel"
import {
  DeepSeekModelListEditor,
  deepseekReadsHarnessCatalog,
  deepseekReadsProviderRoutes,
} from "@/components/settings/deepseek-model-list-editor"
import { DeepSeekProviderRoutesEditor } from "@/components/settings/deepseek-provider-routes-editor"
import { MiniMaxCodeConfigPanel } from "@/components/settings/minimax-code-config-panel"
import { KimiCodeConfigPanel } from "@/components/settings/kimi-code-config-panel"
import { PiConfigPanel } from "@/components/settings/pi-config-panel"
import { QoderConfigPanel } from "@/components/settings/qoder-config-panel"

import {
  type AgentCheckState,
  type RunningActionKind,
  type UiFixAction,
  type UiCheckItem,
  PACKAGE_ACTION_FIX_KINDS,
  getAgentChecks,
  ownCliCopy,
} from "./checks"
import {
  CLAUDE_AUTH_MODES,
  type ClaudeAuthMode,
  claudeThinkingSummariesEnabled,
  setClaudeThinkingSummaries,
  CLAUDE_ATTRIBUTION_HEADER_ENV_KEY,
  CLAUDE_NONESSENTIAL_TRAFFIC_ENV_KEY,
  CLAUDE_ENV_FLAG_ON,
  CLAUDE_ENV_FLAG_OFF,
  CLAUDE_GATEWAY_DISCOVERY_ENV_KEY,
  setClaudeEnvFlagInConfigText,
  type ClaudePromptCacheTtlKey,
  setClaudePromptCacheTtlInConfigText,
  materializeClaudeHardeningFlags,
} from "./claude"
import {
  discardDraft,
  draftChanged,
  type AgentDraft,
  type DraftState,
} from "./agent-draft"
import { type AcpTranslator, sameModelIds, setAcpTranslator } from "./common"
import {
  envMapToText,
  parseEnvText,
  patchEnvText,
  hostToolsAgentModeEnabled,
  setHostToolsAgentMode,
} from "./env"
import {
  splitInstructionsPath,
  rebaseSystemInstructionsDraft,
} from "./system-instructions"
import { rebaseDeepSeekDraft } from "./deepseek"
import {
  type ImportantConfigKey,
  importantEnvKeysByAgent,
  importantFieldsFor,
  extractImportantConfigValues,
  patchImportantConfigText,
  patchEnvByImportantKey,
  applyImportantFieldToDraft,
  buildImportantPatchFromDraft,
} from "./important-fields"
import {
  GEMINI_DEFAULT_API_BASE_URL,
  GEMINI_AUTH_MODES,
  type GeminiAuthMode,
  extractGeminiImportantValues,
  patchGeminiConfigText,
  patchGeminiEnvText,
  patchGeminiAuthMode,
  geminiAuthModeLabel,
  geminiAuthModeHint,
} from "./gemini"
import { OPENCLAW_ENV_KEYS } from "./openclaw"
import {
  CLINE_SIGNIN_PROVIDERS,
  CLINE_CUSTOM_MODEL_PROVIDER,
  CLINE_BYO_PROVIDERS,
  isClineSignInProvider,
  clineAuthCommand,
  extractClineImportantValues,
} from "./cline"
import {
  parseConfigJsonText,
  asObjectRecord,
  findEnvValue,
  buildMergeConfigPayload,
  normalizeConfigText,
} from "./config-json"
import {
  GROK_UNSET,
  GROK_DEFAULT_API_BACKEND,
  GROK_DEFAULT_BASE_URL,
  grokReasoningEffortChoices,
  toggleGrokReasoningEffort,
  GROK_LOGIN_COMMAND,
  type GrokAuthMethod,
  buildGrokSaveOptions,
} from "./grok"
import {
  OPENCODE_PROVIDER_NPM_OPTIONS,
  buildOpenCodeNpmOptions,
  extractOpenCodeConfigValues,
  existingBlockModels,
  patchOpenCodeConfigText,
} from "./opencode"
import { OpenCodeModelCombobox } from "./opencode-model-combobox"
import {
  CODEX_DEFAULT_MODEL_PROVIDER,
  withRootModelOf,
  codexListIsManaged,
  codexWebsocketSwitchApplies,
  CODEX_AUTH_MODES,
  type CodexAuthMode,
  parseCodexAuthJsonText,
  hasCodexChatgptTokens,
  extractCodexImportantValues,
  patchCodexAuthJsonText,
  patchCodexConfigTomlText,
  patchCodexSuppressUnstableFeaturesWarning,
} from "./codex"
import {
  CODEX_SANDBOX_UNSET,
  CODEX_SANDBOX_UNSET_OPTION,
  CODEX_APPROVAL_POLICY_VALUES,
  CODEX_RETIRED_APPROVAL_POLICY,
  type CodexApprovalPolicyChoice,
  CODEX_SANDBOX_MODE_VALUES,
  type CodexSandboxModeChoice,
  CODEX_GRANULAR_KEYS,
  firstRelativeWritableRoot,
  codexWorkspaceWriteApplies,
  codexSandboxSeedsMode,
  codexSandboxSaveConfig,
} from "./codex-sandbox"
import { updateTomlRootStringKey } from "./toml-text"
import {
  boundProviderView,
  bindingModelOf,
  savedBindingOf,
  providerBindingOf,
  configTextForClaudeSave,
  providerToRebindTo,
} from "./provider-binding"
import { parseHermesConfig } from "./hermes"
import { buildAgentDraft } from "./build-agent-draft"
import { isValidCustomVersion, canCheckLatestRelease } from "./versions"
import { ClaudePromptCacheFields } from "./claude-prompt-cache-fields"
import {
  AgentDefaultsSection,
  ClaudeModelDefaults,
  DefaultModelField,
} from "./sections/defaults"
import {
  AgentProviderSection,
  ProviderBindingSelect,
} from "./sections/provider"
import {
  agentSettingsSectionsFor,
  usesGenericEditor,
  type AgentSettingsSectionId,
} from "./sections/registry"
import { AgentSettingsSection } from "./sections/section"
import { useAgentReadiness } from "./use-agent-readiness"

/**
 * Publish a freshly fetched agent list into the custom-agent display map
 * (names + icons behind `getAgentLabel` / `getAgentIconUrl`). The map is
 * normally hydrated by `useAcpAgents`, but that hook lives in the workspace
 * surfaces — the settings window fetches its own list, so without this every
 * custom agent here falls back to the initial-letter glyph.
 */
function publishAgentDisplay(list: AcpAgentInfo[]): void {
  setCustomAgentDisplay(
    list.map((agent) => ({
      agentType: agent.agent_type,
      name: agent.name,
      iconUrl: agent.icon_url,
    }))
  )
}

function statusTone(status: CheckStatus): string {
  if (status === "pass") return "text-green-500"
  if (status === "warn") return "text-yellow-500"
  return "text-red-500"
}

// A list row's status, in this page's words (short: it sits beside the name).
const LIST_STATUS_KEY = {
  ready: "readiness.status.ready",
  checking: "readiness.status.checking",
  installing: "readiness.status.installing",
  install_failed: "readiness.status.installFailed",
  needs_sign_in: "readiness.status.needsSignIn",
  too_old: "readiness.status.tooOld",
  needs_runtime: "readiness.status.needsRuntime",
  not_installed: "readiness.status.notInstalled",
  disabled: "readiness.status.disabled",
  broken: "readiness.status.broken",
  unknown: "readiness.status.unknown",
  unchecked: "readiness.status.unchecked",
} as const satisfies Record<AgentListStatus, string>

// A row's fix, in the readiness rows' own words (`AgentReadiness`), so the
// list and the overview's row name it alike.
const READINESS_FIX_KEY = {
  enable: "fix.enable",
  install: "fix.install",
  install_runtime: "fix.installRuntime",
  use_managed: "fix.useManaged",
  update_mine: "fix.updateMine",
  sign_in: "fix.signIn",
  repair_shared_folder: "fix.repairSharedFolder",
  choose_binary: "fix.chooseBinary",
  use_automatic: "fix.useAutomatic",
} as const satisfies Record<Exclude<ReadinessFix, "unknown">, string>

export interface AcpAgentSettingsProps {
  /** The agent whose details are shown. Given (`null` for none), the page
   *  leaves choosing it to its owner: it neither picks the first agent nor
   *  follows `?agent=`, and asks for a new one with `onSelectAgent`. Left
   *  out, the page keeps the selection itself. */
  selectedAgentType?: AgentType | null
  /** The user chose an agent, or `null` when the one shown went away (a
   *  custom agent removed). */
  onSelectAgent?: (agentType: AgentType | null) => void
  /** Lays out the page's parts; by default the list beside the details
   *  (`renderAgentSettingsSplitLayout`). */
  renderLayout?: (parts: AgentSettingsParts) => ReactNode
}

export function AcpAgentSettings({
  selectedAgentType: controlledSelectedAgentType,
  onSelectAgent,
  renderLayout = renderAgentSettingsSplitLayout,
}: AcpAgentSettingsProps = {}) {
  const ime = useImeGuard()
  const locale = useLocale()
  const t = useTranslations("AcpAgentSettings")
  const tReadiness = useTranslations("AgentReadiness")
  const tCatalogScoped = useTranslations("CodexModelEditor.catalogSource")
  const tCatalog = tCatalogScoped as unknown as CodexCatalogTranslator
  const tModels = useTranslations("ProviderModels")
  const rawTranslator = t as unknown as AcpTranslator
  // The module-level helpers behind `acpText` are called while this component
  // and its children render, so the translator must be published before they
  // run; an effect would leave the first render on the English fallbacks.
  setAcpTranslator((key, values) => rawTranslator(key, values))
  const searchParams = useSearchParams()
  const [agents, setAgents] = useState<AcpAgentInfo[]>([])
  const [loadingAgents, setLoadingAgents] = useState(true)
  const [addCustomOpen, setAddCustomOpen] = useState(false)
  // Registry id of the custom agent being edited; non-null renders the edit
  // instance of the add dialog (its own instance so the two flows never share
  // form state).
  const [editCustomAgentId, setEditCustomAgentId] = useState<string | null>(
    null
  )
  const [removingCustomAgent, setRemovingCustomAgent] = useState(false)
  const [loadingError, setLoadingError] = useState<string | null>(null)
  const [checkState, setCheckState] = useState<
    Partial<Record<AgentType, AgentCheckState>>
  >({})
  const [checking, setChecking] = useState<Partial<Record<AgentType, boolean>>>(
    {}
  )
  const [busyBinaryAction, setBusyBinaryAction] = useState<
    Partial<Record<AgentType, boolean>>
  >({})
  const [runningActionKind, setRunningActionKind] = useState<
    Partial<Record<AgentType, RunningActionKind>>
  >({})
  const [savingEnv, setSavingEnv] = useState<
    Partial<Record<AgentType, boolean>>
  >({})
  const [savingConfig, setSavingConfig] = useState<
    Partial<Record<AgentType, boolean>>
  >({})
  const [savingInstructions, setSavingInstructions] = useState<
    Partial<Record<AgentType, boolean>>
  >({})
  const [modelProviders, setModelProviders] = useState<ModelProviderInfo[]>([])
  const [uninstallConfirmAgent, setUninstallConfirmAgent] =
    useState<AcpAgentInfo | null>(null)
  const [removeConfirmAgent, setRemoveConfirmAgent] =
    useState<AcpAgentInfo | null>(null)
  const [customInstallAgent, setCustomInstallAgent] =
    useState<AcpAgentInfo | null>(null)
  const [customVersionInput, setCustomVersionInput] = useState("")
  // The "Upgrade to unreviewed latest" awaiting confirmation.
  const [upgradeLatestTarget, setUpgradeLatestTarget] = useState<{
    agent: AcpAgentInfo
    version: string
  } | null>(null)
  // The unreviewed latest release found for the agent the detail pane shows,
  // looked up once per visit (see the effect below). Tagged with its agent so
  // it can never surface on another one.
  const [visitLatestRelease, setVisitLatestRelease] = useState<{
    agentType: AgentType
    release: AgentLatestRelease
  } | null>(null)
  const [pluginModalOpen, setPluginModalOpen] = useState(false)
  const [pluginModalAgent, setPluginModalAgent] = useState<AgentType | null>(
    null
  )
  const [expandedChecks, setExpandedChecks] = useState<Record<string, boolean>>(
    {}
  )
  // Check cards the user folded or unfolded by hand since this page mounted.
  const userToggledChecksRef = useRef<Set<string>>(new Set())
  const [ownSelectedAgentType, setSelectedAgentType] =
    useState<AgentType | null>(null)
  const mobileUi = useMobileUi()
  const controlledSelection = controlledSelectedAgentType !== undefined
  const selectedAgentType =
    controlledSelectedAgentType === undefined
      ? ownSelectedAgentType
      : controlledSelectedAgentType
  const selectAgent = useCallback(
    (agentType: AgentType | null) => {
      if (!controlledSelection) setSelectedAgentType(agentType)
      onSelectAgent?.(agentType)
    },
    [controlledSelection, onSelectAgent]
  )
  // Every agent's draft beside what is saved of it (`DraftState`): one state,
  // so a save moves the saved copy in the same update that moves the draft,
  // and an agent whose draft differs from its saved copy has unsaved changes.
  const [draftState, setDraftState] = useState<DraftState>({
    drafts: {},
    saved: {},
  })
  const drafts = draftState.drafts
  // The page's one save is running (for the agent it started on).
  const [pageSaving, setPageSaving] = useState<AgentType | null>(null)
  // Where the user asked to go while the shown agent had unsaved changes.
  const [leaveTarget, setLeaveTarget] = useState<{
    next: AgentType
  } | null>(null)
  // Folded sections the user opened (Advanced), kept across agents.
  const [openSections, setOpenSections] = useState<
    Partial<Record<AgentSettingsSectionId, boolean>>
  >({})
  const readiness = useAgentReadiness()
  const {
    snapshots: readinessSnapshots,
    refresh: refreshReadiness,
    apply: applyReadiness,
    receive: receiveReadiness,
  } = readiness
  // Installing an agent that wasn't there turns it on (the backend does, in
  // the install itself). Its switch follows: the next save would otherwise
  // turn it off again.
  const missingRef = useRef<ReadonlySet<AgentInstanceId>>(new Set())
  // For the list still being read then: it may say what was before.
  const turnedOnRef = useRef(new Set<AgentType>())
  useEffect(() => {
    const turnedOn = readinessSnapshots
      .filter((s) => missingRef.current.has(s.instance) && readsTurnedOn(s))
      .map((s) => instanceKind(s.instance))
    missingRef.current = new Set(
      readinessSnapshots
        .filter(
          (s) =>
            s.launch.type === "blocked" && s.launch.reason === "not_installed"
        )
        .map((s) => s.instance)
    )
    if (turnedOn.length === 0) return
    turnedOn.forEach((kind) => turnedOnRef.current.add(kind))
    setDraftState((state) => {
      const drafts = { ...state.drafts }
      const saved = { ...state.saved }
      for (const kind of turnedOn) {
        const draft = drafts[kind]
        const stored = saved[kind]
        if (draft) drafts[kind] = { ...draft, enabled: true }
        if (stored) saved[kind] = { ...stored, enabled: true }
      }
      return { drafts, saved }
    })
  }, [readinessSnapshots])
  // The agent (and instance) whose diagnostics dialog is open.
  const [diagnosticsTarget, setDiagnosticsTarget] = useState<{
    agentType: AgentType
    instance: AgentInstanceId
  } | null>(null)
  // The instance a readiness "Sign in" opened the sign-in dialog for.
  const [signInInstance, setSignInInstance] = useState<AgentInstanceId | null>(
    null
  )
  const [configErrors, setConfigErrors] = useState<
    Partial<Record<AgentType, string | null>>
  >({})
  const [showApiKeys, setShowApiKeys] = useState<
    Partial<Record<AgentType, boolean>>
  >({})
  // Whether the Grok panel's "advanced (raw config.toml)" escape hatch is open.
  const [grokAdvancedOpen, setGrokAdvancedOpen] = useState(false)
  // Show/hide toggle for the Grok custom-model API key (kept separate from the
  // per-agent `showApiKeys` map, which is keyed by AgentType only).
  const [showGrokCustomKey, setShowGrokCustomKey] = useState(false)
  // True for the WHOLE duration of a Grok save (write + post-save reseed), so
  // both Grok save buttons stay disabled and can't interleave while the draft
  // is being rebuilt from disk.
  const [grokSaving, setGrokSaving] = useState(false)
  const [openCodeProviderId, setOpenCodeProviderId] = useState("")
  const [openCodeNewModelIds, setOpenCodeNewModelIds] = useState<
    Record<string, string>
  >({})
  const [openCodeModelIdDrafts, setOpenCodeModelIdDrafts] = useState<
    Record<string, string>
  >({})
  const [openCodeModelConfigExpanded, setOpenCodeModelConfigExpanded] =
    useState<Record<string, boolean>>({})
  const [openCodeDeleteProviderId, setOpenCodeDeleteProviderId] = useState<
    string | null
  >(null)
  const [openCodeCatalog, setOpenCodeCatalog] = useState<
    OpenCodeCatalogProvider[]
  >([])
  const [openCodeCatalogLoading, setOpenCodeCatalogLoading] = useState(false)
  // True once the catalog fetch has settled at least once (success OR failure).
  // Gates "Add custom provider" so the catalog-id collision check runs against a
  // known set — an empty catalog while still loading must not let a catalog id
  // (e.g. "openai") slip in as a custom provider.
  const [openCodeCatalogReady, setOpenCodeCatalogReady] = useState(false)
  // Dedupe the one-shot catalog fetch without putting volatile state in the
  // effect deps (which would re-run the effect and self-cancel the request).
  const openCodeCatalogRequestedRef = useRef(false)
  const [openCodeConnectOpen, setOpenCodeConnectOpen] = useState(false)
  // Add-a-custom-provider dialog (separate from the catalog connect dialog).
  const [openCodeCustomOpen, setOpenCodeCustomOpen] = useState(false)
  // When set, the connect dialog opens in edit mode for this connected provider.
  const [openCodeEditProviderId, setOpenCodeEditProviderId] = useState<
    string | null
  >(null)
  // OpenCode's integrations as OpenCode reports them (see
  // `opencodeListIntegrations`); empty until loaded or when it is not
  // installed.
  const [openCodeIntegrations, setOpenCodeIntegrations] = useState<
    OpenCodeIntegration[]
  >([])
  const [openCodeIntegrationsLoading, setOpenCodeIntegrationsLoading] =
    useState(false)
  const [openCodeIntegrationsError, setOpenCodeIntegrationsError] = useState<
    string | null
  >(null)
  const openCodeIntegrationsRequestedRef = useRef(false)
  // The provider a credential change is in flight for, so its row can show it.
  const [openCodeCredentialBusy, setOpenCodeCredentialBusy] = useState<
    string | null
  >(null)
  const [dragging, setDragging] = useState<AgentType | null>(null)
  const [reordering, setReordering] = useState(false)
  const pendingOrderRef = useRef<AgentType[] | null>(null)
  const busyActionRef = useRef<Set<AgentType>>(new Set())
  const handledSearchAgentRef = useRef<string | null>(null)
  const agentListRef = useRef<HTMLDivElement | null>(null)
  // Handed to the layout as a callback: an object ref inside the parts would
  // make every part read as a ref during the layout's render.
  const setAgentListContainer = useCallback(
    (element: HTMLDivElement | null) => {
      agentListRef.current = element
    },
    []
  )
  const installStream = useAgentInstallStream()
  const [streamAgentType, setStreamAgentType] = useState<AgentType | null>(null)
  const installLogEndRef = useRef<HTMLDivElement | null>(null)
  const [codexDeviceCode, setCodexDeviceCode] = useState<{
    userCode: string
    verificationUrl: string
    deviceAuthId: string
    interval: number
  } | null>(null)
  const [codexLoginStatus, setCodexLoginStatus] = useState<
    "idle" | "requesting" | "polling" | "success" | "error"
  >("idle")
  const [codexLoginError, setCodexLoginError] = useState<string | null>(null)
  const codexPollCancelledRef = useRef(false)

  const sortedAgents = useMemo(
    () =>
      [...agents].sort(
        (a, b) => a.sort_order - b.sort_order || a.name.localeCompare(b.name)
      ),
    [agents]
  )
  const selectedAgent = useMemo(
    () =>
      sortedAgents.find((agent) => agent.agent_type === selectedAgentType) ??
      null,
    [selectedAgentType, sortedAgents]
  )
  // The release the DeepSeek editors are judged on: installed, else pinned.
  const deepseekVersion =
    selectedAgent?.installed_version ?? selectedAgent?.registry_version ?? null
  const requestedAgentType = useMemo(
    () => searchParams.get("agent"),
    [searchParams]
  )

  const refreshAgents = useCallback(async () => {
    setLoadingAgents(true)
    setLoadingError(null)
    try {
      const [next, providers] = await Promise.all([
        acpListAgents(),
        listModelProviders().catch(() => [] as ModelProviderInfo[]),
      ])
      setAgents(next)
      publishAgentDisplay(next)
      setModelProviders(providers)
      setDraftState((state) => {
        const updated = { ...state.drafts }
        const saved = { ...state.saved }
        for (const agent of next) {
          if (!updated[agent.agent_type]) {
            const enabled =
              agent.enabled || turnedOnRef.current.has(agent.agent_type)
            const built = buildAgentDraft({ ...agent, enabled })
            updated[agent.agent_type] = built
            saved[agent.agent_type] = built
            continue
          }
          // An EXISTING draft is deliberately kept (it may hold in-progress
          // edits) — but for the keys a structured panel owns, keeping it is
          // what loses data: the enable switch persists `draft.envText`
          // wholesale, so a draft still holding this window's pre-refresh
          // values would restore them over whatever another window (or
          // another surface here) just saved. Rebase only those keys; every
          // other key, and every unsaved edit to them, is untouched.
          // The saved copy takes the same rebase: those keys are saved.
          const existing = updated[agent.agent_type]
          if (agent.agent_type === "deepseek" && existing) {
            updated[agent.agent_type] = rebaseDeepSeekDraft(existing, agent)
            const savedCopy = saved[agent.agent_type]
            if (savedCopy) {
              saved[agent.agent_type] = rebaseDeepSeekDraft(savedCopy, agent)
            }
          }
          const current = updated[agent.agent_type]
          if (current) {
            updated[agent.agent_type] = rebaseSystemInstructionsDraft(
              current,
              agent
            )
          }
        }
        return { drafts: updated, saved }
      })
      setConfigErrors((prev) => {
        const updated = { ...prev }
        for (const agent of next) {
          if (typeof updated[agent.agent_type] !== "undefined") continue
          const configText =
            typeof agent.config_json === "string" ? agent.config_json : ""
          updated[agent.agent_type] = parseConfigJsonText(configText).error
        }
        return updated
      })
    } catch (err) {
      const message = toErrorMessage(err)
      setLoadingError(message)
    } finally {
      setLoadingAgents(false)
    }
  }, [])

  const runPreflight = useCallback(
    async (agentType: AgentType, forceRefresh?: boolean) => {
      setChecking((prev) => ({ ...prev, [agentType]: true }))
      try {
        const [resultState, versionState, statusState] =
          await Promise.allSettled([
            acpPreflight(agentType, forceRefresh),
            acpDetectAgentLocalVersion(agentType),
            acpGetAgentStatus(agentType),
          ])

        if (versionState.status === "fulfilled") {
          setAgents((prev) => {
            if (versionState.value === null) return prev
            let changed = false
            const next = prev.map((agent) => {
              if (agent.agent_type !== agentType) return agent
              if (agent.installed_version === versionState.value) return agent
              changed = true
              return { ...agent, installed_version: versionState.value }
            })
            return changed ? next : prev
          })
        }

        // Re-sync `available` from the authoritative backend status. It is
        // recomputed live (e.g. `uvx_agent_launchable` for custom uvx
        // agents), so an install that provisions the runtime flips it true
        // here — otherwise the version-status panel would stay stuck on the
        // unavailable / "runtime not ready" branch with the freshly installed
        // version shown.
        if (statusState.status === "fulfilled") {
          setAgents((prev) => {
            let changed = false
            const next = prev.map((agent) => {
              if (agent.agent_type !== agentType) return agent
              if (agent.available === statusState.value.available) return agent
              changed = true
              return { ...agent, available: statusState.value.available }
            })
            return changed ? next : prev
          })
        }

        if (resultState.status === "fulfilled") {
          setCheckState((prev) => ({
            ...prev,
            [agentType]: { result: resultState.value },
          }))
        } else {
          const message =
            resultState.reason instanceof Error
              ? resultState.reason.message
              : String(resultState.reason)
          setCheckState((prev) => ({
            ...prev,
            [agentType]: { error: message },
          }))
        }
      } catch (err) {
        const message = toErrorMessage(err)
        setCheckState((prev) => ({ ...prev, [agentType]: { error: message } }))
      } finally {
        setChecking((prev) => ({ ...prev, [agentType]: false }))
      }
    },
    []
  )

  useEffect(() => {
    return () => installStream.reset()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  useEffect(() => {
    const container = installLogEndRef.current?.parentElement
    if (container) {
      container.scrollTop = container.scrollHeight
    }
  }, [installStream.logs])

  useEffect(() => {
    if (
      installStream.status === "success" ||
      installStream.status === "failed"
    ) {
      if (streamAgentType) {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- re-checks the agent on disk after the install stream ends
        runPreflight(streamAgentType).catch(() => {})
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [installStream.status])

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- loads the list on mount; the loading flag is part of the load
    refreshAgents().catch((err) => {
      console.error("[Settings] refresh agents failed:", err)
    })
  }, [refreshAgents])

  // The list's states come from readiness; the overview's checks are run
  // for an agent the first time the page shows it (and again on "Refresh").
  const preflightedRef = useRef<Set<AgentType>>(new Set())
  useEffect(() => {
    if (loadingAgents || !selectedAgentType) return
    if (!agents.some((agent) => agent.agent_type === selectedAgentType)) return
    if (preflightedRef.current.has(selectedAgentType)) return
    preflightedRef.current.add(selectedAgentType)

    runPreflight(selectedAgentType).catch((err) => {
      console.error("[Settings] preflight failed:", err)
    })
  }, [agents, loadingAgents, runPreflight, selectedAgentType])

  // `?agent=` is the desktop's way in; a page whose owner picks the agent
  // (`selectedAgentType`) leaves the address to it.
  useEffect(() => {
    if (controlledSelection) return
    if (!requestedAgentType) {
      handledSearchAgentRef.current = null
      return
    }
    if (sortedAgents.length === 0) {
      return
    }
    if (handledSearchAgentRef.current === requestedAgentType) {
      return
    }
    const matched = sortedAgents.find(
      (agent) => agent.agent_type === requestedAgentType
    )
    if (matched) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- applies the `?agent=` URL request once per value (ref-guarded)
      setSelectedAgentType(matched.agent_type)
    }
    handledSearchAgentRef.current = requestedAgentType
  }, [controlledSelection, requestedAgentType, sortedAgents])

  // Bring the selected agent into view when the selection changes, and again
  // when a reload returns the list: it is unmounted while agents load and
  // comes back scrolled to the top. Changes to the list itself must not
  // scroll it — a drag reorders the agents on every row it passes, and
  // following the selected agent then pulls the list away from the pointer.
  // An owner that picks the agent lays the list out itself.
  useEffect(() => {
    if (controlledSelection || loadingAgents || !selectedAgentType) return
    const container = agentListRef.current
    if (!container) return
    const selected = container.querySelector<HTMLElement>(
      `[data-agent-type="${selectedAgentType}"]`
    )
    if (!selected) return
    selected.scrollIntoView({ block: "nearest", behavior: "smooth" })
  }, [controlledSelection, loadingAgents, selectedAgentType])

  // Ordered after the `?agent=` effect above: its queued selection is the
  // `prev` this validates against the refreshed list. An owner that picks the
  // agent (`selectedAgentType`) is left to it: none until it picks one.
  useEffect(() => {
    if (controlledSelection) return
    if (sortedAgents.length === 0) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- keeps the selection valid after the `?agent=` effect of the same commit
      setSelectedAgentType(null)
      return
    }
    setSelectedAgentType((prev) => {
      if (prev && sortedAgents.some((agent) => agent.agent_type === prev)) {
        return prev
      }
      return sortedAgents[0].agent_type
    })
  }, [controlledSelection, sortedAgents])

  // Look up the selected agent's unreviewed latest release once per visit:
  // selecting it (by click, the first auto-select, or `?agent=`) is a visit,
  // and leaving it ends one. Re-renders, agent list refreshes and preflight
  // runs do not ask again, so the lookup keys on the agent's identity only.
  // Every visit starts empty and shows nothing but its own answer: while the
  // lookup runs, or after it fails, there is no offer.
  const latestLookupTarget =
    selectedAgent && canCheckLatestRelease(selectedAgent)
      ? selectedAgent.agent_type
      : null
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- reset paired with the latest-release fetch below
    setVisitLatestRelease(null)
    if (!latestLookupTarget) return
    let current = true
    acpFetchAgentLatestRelease(latestLookupTarget)
      .then((release) => {
        if (current && release) {
          setVisitLatestRelease({ agentType: latestLookupTarget, release })
        }
      })
      .catch((err) => {
        console.warn("[Settings] latest release lookup failed:", err)
      })
    return () => {
      current = false
    }
  }, [latestLookupTarget])

  // A settings save (env or native config) only takes effect on the NEXT agent
  // start, so any running session of that agent stays on its launch-time config
  // until restarted. The backend returns how many running sessions were left
  // stale; surface that as one info toast. Debounced + max-coalesced so a button
  // that saves env AND config together (e.g. Codex, Gemini) shows a single toast
  // rather than one per call.
  const affectedReportRef = useRef<{
    max: number
    timer: ReturnType<typeof setTimeout> | null
  }>({ max: 0, timer: null })
  const reportAffectedSessions = useCallback(
    (affected: number) => {
      const r = affectedReportRef.current
      r.max = Math.max(r.max, affected)
      if (r.timer) clearTimeout(r.timer)
      r.timer = setTimeout(() => {
        const count = affectedReportRef.current.max
        affectedReportRef.current = { max: 0, timer: null }
        if (count > 0) {
          toast.info(t("toasts.affectedRunningSessions", { count }))
        }
      }, 150)
    },
    [t]
  )

  const persistEnv = useCallback(
    async (
      agentType: AgentType,
      enabled: boolean,
      envText: string,
      /** The provider binding to save; absent or null unbinds. */
      binding?: ProviderBindingArgs | null,
      /** The keys a STRUCTURED panel owns, when the env came from one rather
       * than from `draft.envText`. `undefined` for a key deletes it. See the
       * draft sync below. */
      draftEnvPatch?: Record<string, string | undefined>,
      /** Keys the save dropped that the raw editor owns: each leaves the
       *  draft only while it still holds this value when the save lands —
       *  an edit made since is the user's. */
      draftEnvDropIfUnchanged?: Record<string, string>
    ) => {
      const parsedEnv = parseEnvText(envText)
      setSavingEnv((prev) => ({ ...prev, [agentType]: true }))
      try {
        const affected = await acpUpdateAgentEnv(agentType, {
          enabled,
          env: parsedEnv,
          binding: binding ?? null,
        })
        const modelProviderId = binding?.modelProviderId ?? null
        setAgents((prev) =>
          prev.map((agent) =>
            agent.agent_type === agentType
              ? {
                  ...agent,
                  enabled,
                  env: parsedEnv,
                  model_provider_id: modelProviderId,
                  model_provider_protocol:
                    binding?.modelProviderProtocol ?? null,
                  model_provider_model: binding?.modelProviderModel ?? null,
                }
              : agent
          )
        )
        // A structured panel writes env the raw editor never sees, and the
        // agents refetch deliberately preserves existing drafts (to protect
        // in-progress edits). The page's Save persists `draft.envText`, and
        // the enable switch its saved copy, WHOLESALE, so either left holding
        // pre-save text silently undoes the save the moment it runs. Fold the
        // panel's keys into both — in the same commit as `setAgents`, so no
        // await window exists in which the switch could fire with the old
        // text, and no refetch failure can leave it stale.
        //
        // A PATCH, not a wholesale replace: the textarea stays editable while
        // the panel's request is in flight, so overwriting the draft with the
        // panel's own map would erase whatever was typed in the meantime.
        //
        // The saved copy takes the same patch (those keys are now saved), so
        // a panel's save never reads as an unsaved change of the page.
        if (draftEnvPatch) {
          const keys = importantEnvKeysByAgent(agentType)
          const fold = (current: AgentDraft): AgentDraft => {
            const patch = { ...draftEnvPatch }
            if (draftEnvDropIfUnchanged) {
              const draftEnv = parseEnvText(current.envText)
              for (const [key, value] of Object.entries(
                draftEnvDropIfUnchanged
              )) {
                if (draftEnv[key] === value) patch[key] = undefined
              }
            }
            const envText = patchEnvText(current.envText, patch)
            const mergedEnv = parseEnvText(envText)
            return {
              ...current,
              enabled,
              envText,
              modelProviderId,
              // The format too: the page's Save sends the draft's, and an
              // agent that talks two would otherwise go back to the one the
              // draft was built with.
              modelProviderProtocol: binding?.modelProviderProtocol ?? null,
              ...(agentType === "antigravity"
                ? {
                    antigravityBindingModel:
                      binding?.modelProviderModel ?? null,
                  }
                : {}),
              // The structured mirrors read the same keys, so they have to
              // move with the text or the two views disagree.
              apiBaseUrl: findEnvValue(mergedEnv, keys.apiBaseUrl),
              apiKey: findEnvValue(mergedEnv, keys.apiKey),
              model: findEnvValue(mergedEnv, keys.model),
            }
          }
          setDraftState((state) => {
            const current = state.drafts[agentType]
            if (!current) return state
            const savedCopy = state.saved[agentType]
            return {
              drafts: { ...state.drafts, [agentType]: fold(current) },
              saved: {
                ...state.saved,
                [agentType]: fold(savedCopy ?? current),
              },
            }
          })
        }
        reportAffectedSessions(affected)
      } finally {
        setSavingEnv((prev) => ({ ...prev, [agentType]: false }))
      }
    },
    [reportAffectedSessions]
  )

  // The file now holds `content`: an editor still showing it is clean again,
  // and one the user kept typing in stays dirty against the new baseline.
  const markSystemInstructionsSaved = useCallback(
    (agentType: AgentType, content: string) => {
      setDraftState((state) => {
        const draft = state.drafts[agentType]
        if (!draft || draft.systemInstructionsBaseline === content) return state
        return {
          ...state,
          drafts: {
            ...state.drafts,
            [agentType]: { ...draft, systemInstructionsBaseline: content },
          },
        }
      })
    },
    []
  )

  const persistSystemInstructions = useCallback(
    async (
      agentType: AgentType,
      content: string,
      filePath: string | null | undefined
    ): Promise<boolean> => {
      setSavingInstructions((prev) => ({ ...prev, [agentType]: true }))
      try {
        const affected = await acpUpdateAgentConfig(agentType, {
          system_instructions_content: content,
          system_instructions_file_path: filePath ?? null,
        })
        reportAffectedSessions(affected)
        setAgents((prev) =>
          prev.map((agent) =>
            agent.agent_type === agentType
              ? {
                  ...agent,
                  system_instructions_content: content,
                }
              : agent
          )
        )
        markSystemInstructionsSaved(agentType, content)
        toast.success(t("toasts.systemInstructionsSaved"), {
          description: t("toasts.configSavedHint"),
        })
        return true
      } catch (err) {
        console.error("[Settings] save system instructions failed:", err)
        const message = toErrorMessage(err)
        toast.error(t("toasts.saveSystemInstructionsFailed"), {
          description: message,
        })
        return false
      } finally {
        setSavingInstructions((prev) => ({ ...prev, [agentType]: false }))
      }
    },
    [markSystemInstructionsSaved, reportAffectedSessions, t]
  )

  const persistConfig = useCallback(
    async (
      agentType: AgentType,
      configText: string,
      options?: {
        systemInstructionsText?: string
        systemInstructionsFilePath?: string
        codexAuthJsonText?: string
        codexConfigTomlText?: string
        codexConfigTomlBaseline?: string
        codexModelCatalog?: string
        codexSandbox?: CodexSandboxStructuredConfig
        grokConfigTomlText?: string
        grokStructured?: GrokStructuredConfig
      }
    ) => {
      // OpenCode's config is JSONC and is sent as written (comments and all);
      // every other agent's is strict JSON.
      const parseError =
        agentType === "open_code"
          ? parseJsoncObject(configText).error
          : parseConfigJsonText(configText).error
      if (parseError) {
        throw new Error(parseError)
      }
      const codexAuthJsonText = options?.codexAuthJsonText
      if (agentType === "codex" && typeof codexAuthJsonText === "string") {
        const authError = parseCodexAuthJsonText(codexAuthJsonText)
        if (authError) {
          throw new Error(authError)
        }
      }
      const normalizedConfig =
        agentType === "open_code"
          ? configText.trim()
            ? configText
            : ""
          : normalizeConfigText(configText)
      // For agents using merge strategy, mark removed keys as null
      // so the backend merge_json_values can delete them from disk.
      let configForPersist =
        agentType === "open_code" && !normalizedConfig ? "{}" : normalizedConfig
      const usesMerge =
        agentType === "claude_code" ||
        agentType === "gemini" ||
        agentType === "open_claw"
      if (usesMerge) {
        const originalAgent = agents.find((a) => a.agent_type === agentType)
        // Diff even when the current config emptied to "" so removed keys still
        // produce null-deletion patches (`configForPersist` would otherwise be
        // "" → a null config_json no-op that leaves the stale key on disk).
        configForPersist =
          buildMergeConfigPayload(configText, originalAgent?.config_json) ?? ""
      }
      setSavingConfig((prev) => ({ ...prev, [agentType]: true }))
      try {
        const affected = await acpUpdateAgentConfig(agentType, {
          config_json: configForPersist || null,
          system_instructions_content:
            typeof options?.systemInstructionsText === "string"
              ? options.systemInstructionsText
              : null,
          system_instructions_file_path:
            options?.systemInstructionsFilePath ?? null,
          codex_auth_json:
            typeof codexAuthJsonText === "string" ? codexAuthJsonText : null,
          codex_config_toml:
            typeof options?.codexConfigTomlText === "string"
              ? options.codexConfigTomlText
              : null,
          codex_config_toml_baseline:
            typeof options?.codexConfigTomlBaseline === "string"
              ? options.codexConfigTomlBaseline
              : null,
          codex_model_catalog:
            typeof options?.codexModelCatalog === "string"
              ? options.codexModelCatalog
              : null,
          codex_sandbox: options?.codexSandbox ?? null,
          grok_config_toml:
            typeof options?.grokConfigTomlText === "string"
              ? options.grokConfigTomlText
              : null,
          grok_structured: options?.grokStructured ?? null,
        })
        reportAffectedSessions(affected)
        setAgents((prev) =>
          prev.map((agent) =>
            agent.agent_type === agentType
              ? {
                  ...agent,
                  config_json: normalizedConfig || null,
                  system_instructions_content:
                    typeof options?.systemInstructionsText === "string"
                      ? options.systemInstructionsText
                      : agent.system_instructions_content,
                  codex_auth_json:
                    typeof codexAuthJsonText === "string"
                      ? codexAuthJsonText
                      : agent.codex_auth_json,
                  codex_config_toml:
                    typeof options?.codexConfigTomlText === "string"
                      ? options.codexConfigTomlText
                      : agent.codex_config_toml,
                  grok_config_toml:
                    typeof options?.grokConfigTomlText === "string"
                      ? options.grokConfigTomlText
                      : agent.grok_config_toml,
                  grok_settings: options?.grokStructured
                    ? {
                        default_reasoning_effort:
                          options.grokStructured.defaultReasoningEffort,
                        permission_mode: options.grokStructured.permissionMode,
                        // buildGrokStructuredConfig already trims/gates/clamps
                        // these to what the backend writes, so mirror them
                        // directly (reseedGrokDraft re-reads disk right after).
                        custom_model_id: options.grokStructured.customModelId,
                        custom_base_url: options.grokStructured.customBaseUrl,
                        custom_api_key: options.grokStructured.customApiKey,
                        custom_api_backend:
                          options.grokStructured.customApiBackend,
                        custom_context_window:
                          options.grokStructured.customContextWindow,
                        // null = levels left as they were.
                        custom_reasoning_efforts: options.grokStructured
                          .customModelId
                          ? (options.grokStructured.customReasoningEfforts ??
                            agent.grok_settings?.custom_reasoning_efforts ??
                            [])
                          : [],
                        auto_compact_threshold_percent:
                          options.grokStructured.autoCompactThresholdPercent,
                      }
                    : agent.grok_settings,
                }
              : agent
          )
        )
        if (typeof options?.systemInstructionsText === "string") {
          markSystemInstructionsSaved(agentType, options.systemInstructionsText)
        }
      } finally {
        setSavingConfig((prev) => ({ ...prev, [agentType]: false }))
      }
    },
    [agents, markSystemInstructionsSaved, reportAffectedSessions]
  )

  // After a Grok save, re-read the merged on-disk config and rebuild the Grok
  // draft. The agents-updated refetch deliberately does NOT overwrite existing
  // drafts (to preserve in-progress edits), so without this the collapsed raw
  // editor and the structured dropdowns could drift out of sync with disk (the
  // structured merge and the raw editor each write keys the other doesn't echo).
  const reseedAgentDraft = useCallback(
    async (agentType: AgentType, onlyIfStill?: AgentDraft) => {
      try {
        const fresh = await acpListAgents()
        setAgents(fresh)
        publishAgentDisplay(fresh)
        const agent = fresh.find((a) => a.agent_type === agentType)
        if (agent) {
          // `onlyIfStill`: the draft a save submitted. An edit made while the
          // save was in flight replaced it, and is kept — with the draft's own
          // baseline, which still matches its text — against a saved copy
          // rebuilt from disk, so it still reads as unsaved.
          const fresh = buildAgentDraft(agent)
          setDraftState((state) => {
            const kept =
              onlyIfStill &&
              state.drafts[agentType] &&
              state.drafts[agentType] !== onlyIfStill
            return {
              drafts: kept
                ? state.drafts
                : { ...state.drafts, [agentType]: fresh },
              saved: { ...state.saved, [agentType]: fresh },
            }
          })
        }
      } catch (err) {
        // Non-fatal: the save already committed, and the agents-updated
        // subscription will resync shortly — never surface this as a save failure.
        console.error(`[Settings] reseed ${agentType} draft failed:`, err)
      }
    },
    []
  )

  const reseedGrokDraft = useCallback(
    () => reseedAgentDraft("grok"),
    [reseedAgentDraft]
  )

  const runBinaryAction = useCallback(
    async (
      agent: AcpAgentInfo,
      mode: "download" | "upgrade",
      kind?: RunningActionKind,
      versionOverride?: string
    ) => {
      if (busyActionRef.current.has(agent.agent_type)) return
      busyActionRef.current.add(agent.agent_type)
      setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: true }))
      setRunningActionKind((prev) => ({
        ...prev,
        [agent.agent_type]:
          kind ?? (mode === "download" ? "download_binary" : "upgrade_binary"),
      }))
      // A custom-version install must replace whatever is cached, otherwise a
      // higher cached version would still win on connect.
      const clearCache = mode === "upgrade" || Boolean(versionOverride)
      const actionLabel =
        kind === "upgrade_latest"
          ? t("actions.upgrade")
          : versionOverride
            ? t("actions.customInstall")
            : mode === "upgrade"
              ? t("actions.upgrade")
              : t("actions.install")
      const taskId = randomUUID()
      setStreamAgentType(agent.agent_type)
      await installStream.start(taskId)
      try {
        if (clearCache) {
          await acpClearBinaryCache(agent.agent_type)
        }
        await acpDownloadAgentBinary(
          agent.agent_type,
          taskId,
          versionOverride ?? null
        )
        void refreshReadiness(formatAgentInstanceId(agent.agent_type))
        await runPreflight(agent.agent_type)
        const detectedVersion = await acpDetectAgentLocalVersion(
          agent.agent_type
        )
        setAgents((prev) =>
          prev.map((item) =>
            item.agent_type === agent.agent_type
              ? { ...item, installed_version: detectedVersion }
              : item
          )
        )
        toast.success(
          t("toasts.agentActionCompleted", {
            name: agent.name,
            action: actionLabel,
          }),
          {
            description: detectedVersion
              ? t("toasts.localVersion", { version: detectedVersion })
              : t("toasts.installCompletedVersionLater"),
          }
        )
      } catch (err) {
        const message = toErrorMessage(err)
        toast.error(
          t("toasts.agentActionFailed", {
            name: agent.name,
            action: actionLabel,
          }),
          {
            description: message,
          }
        )
        if (clearCache) {
          // The cache was cleared before downloading, so a failure here may
          // have removed the previously working binary — resync local state so
          // the UI doesn't keep showing a phantom version.
          try {
            const detected = await acpDetectAgentLocalVersion(agent.agent_type)
            setAgents((prev) =>
              prev.map((item) =>
                item.agent_type === agent.agent_type
                  ? { ...item, installed_version: detected ?? null }
                  : item
              )
            )
          } catch (detectErr) {
            console.error(
              "[Settings] failed to resync installed version after binary install failure:",
              detectErr
            )
          }
        }
        throw err
      } finally {
        busyActionRef.current.delete(agent.agent_type)
        setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: false }))
        setRunningActionKind((prev) => ({
          ...prev,
          [agent.agent_type]: undefined,
        }))
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [runPreflight, t, installStream.start]
  )

  const runNpxAction = useCallback(
    async (
      agent: AcpAgentInfo,
      mode: "install" | "upgrade",
      versionOverride?: string,
      kind?: RunningActionKind
    ) => {
      if (busyActionRef.current.has(agent.agent_type)) return
      busyActionRef.current.add(agent.agent_type)
      setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: true }))
      setRunningActionKind((prev) => ({
        ...prev,
        [agent.agent_type]:
          kind ??
          (versionOverride
            ? "custom_install"
            : mode === "install"
              ? "install_npx"
              : "upgrade_npx"),
      }))
      // A custom-version install forces a clean reinstall so the requested
      // version replaces whatever is currently installed.
      const cleanFirst = mode === "upgrade" || Boolean(versionOverride)
      const actionLabel =
        kind === "upgrade_latest"
          ? t("actions.upgrade")
          : versionOverride
            ? t("actions.customInstall")
            : mode === "upgrade"
              ? t("actions.upgrade")
              : t("actions.install")
      const taskId = randomUUID()
      setStreamAgentType(agent.agent_type)
      await installStream.start(taskId)
      try {
        const installedVersion = await acpPrepareNpxAgent(
          agent.agent_type,
          agent.registry_version,
          taskId,
          cleanFirst,
          versionOverride ?? null
        )
        setAgents((prev) =>
          prev.map((item) =>
            item.agent_type === agent.agent_type
              ? { ...item, installed_version: installedVersion }
              : item
          )
        )
        // A native agent's install looks again by itself.
        if (agent.distribution_type !== "native") {
          void refreshReadiness(formatAgentInstanceId(agent.agent_type))
        }
        await runPreflight(agent.agent_type)
        const detectedVersion = await acpDetectAgentLocalVersion(
          agent.agent_type
        )
        if (detectedVersion && detectedVersion !== installedVersion) {
          setAgents((prev) =>
            prev.map((item) =>
              item.agent_type === agent.agent_type
                ? { ...item, installed_version: detectedVersion }
                : item
            )
          )
        }
        const finalVersion = detectedVersion ?? installedVersion
        toast.success(
          t("toasts.agentActionCompleted", {
            name: agent.name,
            action: actionLabel,
          }),
          {
            description: finalVersion
              ? t("toasts.localVersion", { version: finalVersion })
              : t("toasts.installCompletedVersionLater"),
          }
        )
      } catch (err) {
        const message = toErrorMessage(err)
        // Stopped by the user: what was there before still is.
        if (isInstallCancelled(message)) return
        const hintKey = getInstallErrorHintKey(message)
        toast.error(
          t("toasts.agentActionFailed", {
            name: agent.name,
            action: actionLabel,
          }),
          {
            description: hintKey ? t(hintKey, { name: agent.name }) : message,
          }
        )
        if (cleanFirst) {
          // Clean reinstall may have removed the old install before failing —
          // resync local state so the UI doesn't keep showing a phantom version.
          try {
            const detected = await acpDetectAgentLocalVersion(agent.agent_type)
            setAgents((prev) =>
              prev.map((item) =>
                item.agent_type === agent.agent_type
                  ? { ...item, installed_version: detected ?? null }
                  : item
              )
            )
          } catch (detectErr) {
            console.error(
              "[Settings] failed to resync installed version after upgrade failure:",
              detectErr
            )
          }
        }
        throw err
      } finally {
        busyActionRef.current.delete(agent.agent_type)
        setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: false }))
        setRunningActionKind((prev) => ({
          ...prev,
          [agent.agent_type]: undefined,
        }))
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [runPreflight, t, installStream.start]
  )

  /**
   * Remove a custom agent's definition. Recorded transcripts are kept — the
   * conversations that reference this agent are still readable afterwards,
   * they just cannot be resumed. Deleting them is a separate, explicit action.
   *
   * Confirmation happens in the `removeConfirmAgent` AlertDialog, never via
   * `window.confirm`: the Tauri webview does not reliably block on the native
   * prompt, so the deletion used to run before the user answered.
   */
  const handleRemoveCustomAgent = useCallback(
    async (agent: AcpAgentInfo) => {
      const id = customAgentId(agent.agent_type)
      if (!id) return
      setRemovingCustomAgent(true)
      try {
        await acpDeleteCustomAgent(id, false)
        toast.success(t("customAgentRemoved", { name: agent.name }))
        selectAgent(null)
        await refreshAgents()
      } catch (err) {
        toast.error(toErrorMessage(err))
      } finally {
        setRemovingCustomAgent(false)
      }
    },
    [refreshAgents, selectAgent, t]
  )

  const runUninstallAction = useCallback(
    async (agent: AcpAgentInfo) => {
      if (busyActionRef.current.has(agent.agent_type)) return
      busyActionRef.current.add(agent.agent_type)
      setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: true }))
      setRunningActionKind((prev) => ({
        ...prev,
        [agent.agent_type]:
          agent.distribution_type === "binary"
            ? "uninstall_binary"
            : "uninstall_npx",
      }))
      const taskId = randomUUID()
      setStreamAgentType(agent.agent_type)
      await installStream.start(taskId)
      try {
        await acpUninstallAgent(agent.agent_type, taskId)
        setAgents((prev) =>
          prev.map((item) =>
            item.agent_type === agent.agent_type
              ? { ...item, installed_version: null }
              : item
          )
        )
        await runPreflight(agent.agent_type)
        toast.success(t("toasts.uninstallCompleted", { name: agent.name }), {
          description: t("toasts.localVersionRemoved"),
        })
      } catch (err) {
        const message = toErrorMessage(err)
        const hintKey = getInstallErrorHintKey(message)
        toast.error(t("toasts.uninstallFailed", { name: agent.name }), {
          description: hintKey ? t(hintKey, { name: agent.name }) : message,
        })
        throw err
      } finally {
        busyActionRef.current.delete(agent.agent_type)
        setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: false }))
        setRunningActionKind((prev) => ({
          ...prev,
          [agent.agent_type]: undefined,
        }))
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [runPreflight, t, installStream.start]
  )

  // Install ONLY the uv runtime (uvx) — separate from preparing a uvx agent's
  // package. Triggered by the uv preflight check's "Install uv" fix. On success
  // `runPreflight` re-syncs the uv check + `available`, unblocking the agent's
  // version-status install action.
  const runUvInstall = useCallback(
    async (agent: AcpAgentInfo) => {
      if (busyActionRef.current.has(agent.agent_type)) return
      busyActionRef.current.add(agent.agent_type)
      setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: true }))
      setRunningActionKind((prev) => ({
        ...prev,
        [agent.agent_type]: "install_uv",
      }))
      const actionLabel = t("actions.install")
      const taskId = randomUUID()
      setStreamAgentType(agent.agent_type)
      await installStream.start(taskId)
      try {
        await acpInstallUvTool(taskId)
        await runPreflight(agent.agent_type)
        toast.success(
          t("toasts.agentActionCompleted", { name: "uv", action: actionLabel })
        )
      } catch (err) {
        const message = toErrorMessage(err)
        toast.error(
          t("toasts.agentActionFailed", { name: "uv", action: actionLabel }),
          { description: message }
        )
        throw err
      } finally {
        busyActionRef.current.delete(agent.agent_type)
        setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: false }))
        setRunningActionKind((prev) => ({
          ...prev,
          [agent.agent_type]: undefined,
        }))
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [runPreflight, t, installStream.start]
  )

  // Upgrade an agent Codeg does not install (Kiro CLI) through its own
  // updater. The updater succeeds whether or not a newer build existed, so the
  // toast compares the version before and after instead of always claiming an
  // upgrade.
  const runSystemUpdate = useCallback(
    async (agent: AcpAgentInfo) => {
      if (busyActionRef.current.has(agent.agent_type)) return
      busyActionRef.current.add(agent.agent_type)
      setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: true }))
      setRunningActionKind((prev) => ({
        ...prev,
        [agent.agent_type]: "upgrade_system",
      }))
      const actionLabel = t("actions.upgrade")
      const previous = agent.installed_version
      const taskId = randomUUID()
      setStreamAgentType(agent.agent_type)
      await installStream.start(taskId)
      try {
        const version = await acpUpdateSystemAgent(agent.agent_type, taskId)
        setAgents((prev) =>
          prev.map((item) =>
            item.agent_type === agent.agent_type
              ? { ...item, installed_version: version }
              : item
          )
        )
        await runPreflight(agent.agent_type)
        if (version && version === previous) {
          toast.success(
            t("toasts.systemAgentAlreadyLatest", {
              name: agent.name,
              version,
            })
          )
        } else {
          toast.success(
            t("toasts.agentActionCompleted", {
              name: agent.name,
              action: actionLabel,
            }),
            {
              description: version
                ? t("toasts.localVersion", { version })
                : t("toasts.installCompletedVersionLater"),
            }
          )
        }
      } catch (err) {
        const message = toErrorMessage(err)
        toast.error(
          t("toasts.agentActionFailed", {
            name: agent.name,
            action: actionLabel,
          }),
          { description: message }
        )
        throw err
      } finally {
        busyActionRef.current.delete(agent.agent_type)
        setBusyBinaryAction((prev) => ({ ...prev, [agent.agent_type]: false }))
        setRunningActionKind((prev) => ({
          ...prev,
          [agent.agent_type]: undefined,
        }))
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [runPreflight, t, installStream.start]
  )

  const handleFixAction = async (agent: AcpAgentInfo, action: UiFixAction) => {
    if (
      busyBinaryAction[agent.agent_type] ||
      busyActionRef.current.has(agent.agent_type)
    ) {
      return
    }
    if (action.kind === "open_url") {
      await openUrl(action.payload)
      return
    }
    if (action.kind === "download_binary") {
      await runBinaryAction(agent, "download")
      return
    }
    if (action.kind === "upgrade_binary") {
      await runBinaryAction(agent, "upgrade")
      return
    }
    if (action.kind === "install_npx") {
      await runNpxAction(agent, "install")
      return
    }
    if (action.kind === "upgrade_npx") {
      await runNpxAction(agent, "upgrade")
      return
    }
    if (action.kind === "uninstall_binary" || action.kind === "uninstall_npx") {
      setUninstallConfirmAgent(agent)
      return
    }
    if (action.kind === "redownload_binary") {
      await runBinaryAction(agent, "upgrade", "redownload_binary")
      return
    }
    if (action.kind === "manage_opencode_plugins") {
      setPluginModalAgent(agent.agent_type)
      setPluginModalOpen(true)
      return
    }
    if (action.kind === "install_uv") {
      await runUvInstall(agent)
      return
    }
    if (action.kind === "upgrade_system") {
      await runSystemUpdate(agent)
      return
    }
    if (action.kind === "custom_install") {
      setCustomVersionInput("")
      setCustomInstallAgent(agent)
      return
    }
    if (action.kind === "upgrade_latest") {
      setUpgradeLatestTarget({ agent, version: action.payload })
      return
    }
    await runPreflight(agent.agent_type)
  }

  const confirmRemoveCustomAgent = useCallback(() => {
    if (!removeConfirmAgent) return
    const target = removeConfirmAgent
    handleRemoveCustomAgent(target)
      .catch((err) => {
        console.error("[Settings] remove custom agent failed:", err)
      })
      .finally(() => {
        setRemoveConfirmAgent(null)
      })
  }, [handleRemoveCustomAgent, removeConfirmAgent])

  const confirmUninstall = useCallback(() => {
    if (!uninstallConfirmAgent) return
    const target = uninstallConfirmAgent
    runUninstallAction(target)
      .catch((err) => {
        console.error("[Settings] uninstall action failed:", err)
      })
      .finally(() => {
        setUninstallConfirmAgent(null)
      })
  }, [runUninstallAction, uninstallConfirmAgent])

  const confirmCustomInstall = useCallback(() => {
    if (!customInstallAgent) return
    const agent = customInstallAgent
    const version = customVersionInput.trim()
    if (!isValidCustomVersion(version)) return
    // Close immediately; progress streams into the detail panel log, and any
    // failure is surfaced via toast inside the run* actions.
    const run =
      agent.distribution_type === "binary"
        ? runBinaryAction(agent, "upgrade", "custom_install", version)
        : runNpxAction(agent, "upgrade", version)
    run.catch((err) => {
      console.error("[Settings] custom install failed:", err)
    })
    setCustomInstallAgent(null)
  }, [customInstallAgent, customVersionInput, runBinaryAction, runNpxAction])

  // Custom install's path with the offered version filled in — the same clean
  // reinstall, never a fallback to the recommended version on failure.
  const confirmUpgradeLatest = useCallback(() => {
    if (!upgradeLatestTarget) return
    const { agent, version } = upgradeLatestTarget
    const run =
      agent.distribution_type === "binary"
        ? runBinaryAction(agent, "upgrade", "upgrade_latest", version)
        : runNpxAction(agent, "upgrade", version, "upgrade_latest")
    run.catch((err) => {
      console.error("[Settings] upgrade to latest failed:", err)
    })
    setUpgradeLatestTarget(null)
  }, [runBinaryAction, runNpxAction, upgradeLatestTarget])

  const persistReorder = useCallback(
    async (order: AgentType[]) => {
      if (order.length === 0) return
      setReordering(true)
      try {
        await acpReorderAgents(order)
      } catch (err) {
        console.error("[Settings] reorder agents failed:", err)
        const message = toErrorMessage(err)
        toast.error(t("toasts.saveAgentOrderFailed"), {
          description: message,
        })
        await refreshAgents()
      } finally {
        setReordering(false)
      }
    },
    [refreshAgents, t]
  )

  const handleReorder = useCallback((next: AcpAgentInfo[]) => {
    const reordered = next.map((agent, index) => ({
      ...agent,
      sort_order: index,
    }))
    setAgents(reordered)
    pendingOrderRef.current = reordered.map((agent) => agent.agent_type)
  }, [])

  // A drag ended: save the order it reached (none if it moved nothing).
  const commitReorder = useCallback(() => {
    const order = pendingOrderRef.current
    pendingOrderRef.current = null
    setDragging(null)
    if (order && !reordering) {
      persistReorder(order).catch((err) => {
        console.error("[Settings] reorder agents failed:", err)
      })
    }
  }, [persistReorder, reordering])

  // "Refresh": the row's readiness, and the overview's checks with it.
  const recheckAgent = useCallback(
    (agentType: AgentType) => {
      void refreshReadiness(formatAgentInstanceId(agentType))
      runPreflight(agentType, true).catch((err) => {
        console.error("[Settings] single preflight failed:", err)
      })
    },
    [refreshReadiness, runPreflight]
  )

  // One package operation at a time across ALL agents: while any
  // install/upgrade/uninstall runs, every agent's package-action buttons are
  // disabled — the busy flag is keyed per agent, so without this, selecting
  // another agent in the list offers a second, concurrent install. The
  // spinner stays precise via the per-agent `runningActionKind`.
  const anyBinaryActionBusy = Object.values(busyBinaryAction).some(Boolean)

  const renderFixButton = (
    agent: AcpAgentInfo,
    fix: UiFixAction,
    index: number,
    className?: string
  ) => {
    const busyGated =
      anyBinaryActionBusy && PACKAGE_ACTION_FIX_KINDS.includes(fix.kind)
    const running = runningActionKind[agent.agent_type] === fix.kind
    return (
      <Button
        key={`${fix.label}-${index}`}
        size="xs"
        variant="outline"
        className={cn(
          "h-6 bg-muted/30 hover:bg-muted/50",
          // Two disabled looks: while the global one-package-op-
          // at-a-time gate is busy, every parked package action
          // dims (backend-disabled or not) so the lockout shows
          // on agents other than the busy one; only the button
          // showing the spinner, and — when the gate is idle — a
          // backend-declared inapplicable fix, keep the full-
          // opacity chip look.
          busyGated && !running
            ? "disabled:opacity-50"
            : "disabled:bg-muted/30 disabled:opacity-100",
          // The unreviewed-latest offer installs a release nobody has vetted,
          // so it wears the warning tone, disabled or not.
          fix.kind === "upgrade_latest" &&
            "border-amber-500/40 bg-amber-500/10 text-amber-700 hover:bg-amber-500/20 hover:text-amber-800 disabled:bg-amber-500/10 dark:text-amber-300 dark:hover:text-amber-200",
          className
        )}
        disabled={("disabled" in fix && fix.disabled === true) || busyGated}
        onClick={() => {
          handleFixAction(agent, fix).catch((err) => {
            console.error("[Settings] fix action failed:", err)
          })
        }}
      >
        {running ? (
          <Loader2 className="h-3 w-3 animate-spin" />
        ) : fix.kind === "download_binary" ||
          fix.kind === "install_npx" ||
          fix.kind === "install_uv" ? (
          <Download className="h-3 w-3" />
        ) : fix.kind === "upgrade_binary" ||
          fix.kind === "upgrade_npx" ||
          fix.kind === "redownload_binary" ||
          fix.kind === "upgrade_latest" ||
          fix.kind === "upgrade_system" ? (
          <Wrench className="h-3 w-3" />
        ) : fix.kind === "uninstall_binary" || fix.kind === "uninstall_npx" ? (
          <Trash2 className="h-3 w-3" />
        ) : fix.kind === "manage_opencode_plugins" ? (
          // OpenCode 2 installs its plugins itself; this opens the list.
          <Puzzle className="h-3 w-3" />
        ) : fix.kind === "custom_install" ? (
          <PackagePlus className="h-3 w-3" />
        ) : null}
        {fix.label}
      </Button>
    )
  }

  const renderCheck = (agent: AcpAgentInfo, check: UiCheckItem) => {
    const checkKey = `${agent.agent_type}:${check.check_id}`
    const expanded = expandedChecks[checkKey] ?? check.status !== "pass"
    const footerFixes = check.footerFixes ?? []

    return (
      <div
        key={check.check_id}
        className="rounded-md border bg-muted/20 px-3 py-2 space-y-2"
      >
        <button
          type="button"
          className="w-full flex items-center justify-between gap-2 text-left"
          onClick={() => {
            userToggledChecksRef.current.add(checkKey)
            setExpandedChecks((prev) => ({
              ...prev,
              [checkKey]: !expanded,
            }))
          }}
        >
          <div className="min-w-0 flex items-center gap-1.5">
            {expanded ? (
              <ChevronDown className="h-3.5 w-3.5 text-muted-foreground shrink-0" />
            ) : (
              <ChevronRight className="h-3.5 w-3.5 text-muted-foreground shrink-0" />
            )}
            <span className="text-xs font-medium truncate">{check.label}</span>
          </div>
          <span
            className={`text-2xs font-semibold shrink-0 ${statusTone(check.status)}`}
          >
            {check.status.toUpperCase()}
          </span>
        </button>

        {/* Below `sm` the fixes go under the message, which then has the
            row's width to itself. */}
        {expanded && (
          <div className="flex flex-col gap-2 sm:flex-row sm:items-start sm:justify-between">
            <div className="min-w-0 text-2xs text-muted-foreground break-words">
              {check.message}
            </div>
            {check.fixes.length > 0 && (
              <div className="flex flex-wrap gap-1.5 sm:justify-end sm:max-w-[13.75rem] shrink-0">
                {check.fixes.map((fix, index) =>
                  renderFixButton(agent, fix, index)
                )}
              </div>
            )}
          </div>
        )}
        {/*
          Never wrapped apart: the unreviewed-latest offer holds the row's
          start and Custom install its end, the offer's auto end margin taking
          up the slack. When the row runs out of width the labels wrap instead
          (Button's base classes forbid both shrinking and wrapping, hence the
          overrides). Custom install gives way down to its longest word, the
          flex default minimum; the offer takes what is left and only below
          its own longest word breaks inside one, which
          `overflow-wrap: anywhere` allows for a long version such as
          `2026.10.03-abcdef1`. Below `sm` there is no room for that, and the
          two go on lines of their own instead.
        */}
        {expanded && footerFixes.length > 0 && (
          <div className="flex flex-wrap items-start justify-end gap-1.5 sm:flex-nowrap">
            {footerFixes.map((fix, index) =>
              renderFixButton(
                agent,
                fix,
                index,
                cn(
                  "h-auto min-h-6 shrink rounded-2xl py-1 text-left whitespace-normal",
                  fix.kind === "upgrade_latest" &&
                    "me-auto min-w-0 [overflow-wrap:anywhere]"
                )
              )
            )}
          </div>
        )}
      </div>
    )
  }

  const selectedCurrent = selectedAgent
    ? checkState[selectedAgent.agent_type]
    : undefined
  const selectedDraft = selectedAgent
    ? (drafts[selectedAgent.agent_type] ?? buildAgentDraft(selectedAgent))
    : null
  const selectedConfigError = selectedAgent
    ? (configErrors[selectedAgent.agent_type] ?? null)
    : null
  const selectedIsSaving = selectedAgent
    ? Boolean(
        savingEnv[selectedAgent.agent_type] ||
        savingConfig[selectedAgent.agent_type]
      )
    : false
  // The Grok save spans config + env + reseed as one action under `grokSaving`
  // (the per-command saving flags clear before the reseed). While it runs, the
  // env editor and the enable switch would move the same envText/enabled the
  // Grok save captured, so they wait too — scoped to Grok so other agents are
  // unaffected.
  const selectedGrokSaving = selectedAgent?.agent_type === "grok" && grokSaving
  const selectedIsSavingConfig = selectedAgent
    ? Boolean(savingConfig[selectedAgent.agent_type])
    : false
  const selectedIsSavingInstructions = selectedAgent
    ? Boolean(savingInstructions[selectedAgent.agent_type])
    : false
  const selectedAgentKind = selectedAgent?.agent_type ?? null

  // The providers serving a format this agent talks.
  const selectedModelProviders = useMemo(() => {
    if (!selectedAgent) return []
    return compatibleProviders(selectedAgent.agent_type, modelProviders)
  }, [modelProviders, selectedAgent])
  /** The bound provider in the draft, and the format it is talked in. */
  const selectedBoundProvider = useMemo(() => {
    if (!selectedAgent || selectedDraft?.modelProviderId == null) return null
    const provider = modelProviders.find(
      (p) => p.id === selectedDraft.modelProviderId
    )
    if (!provider) return null
    const protocol = effectiveProtocol(
      selectedAgent.agent_type,
      provider,
      selectedDraft.modelProviderProtocol
    )
    if (!protocol) return null
    return {
      provider,
      protocol,
      baseUrl: endpointUrl(provider, protocol) ?? "",
      protocols: sharedProtocols(selectedAgent.agent_type, provider),
    }
  }, [modelProviders, selectedAgent, selectedDraft])

  // The models a custom Claude gateway lists, for its model fields and the
  // extra /model rows — asked the way Claude sends this key: as a Bearer
  // token (`ANTHROPIC_AUTH_TOKEN`).
  const claudeProviderModels = useProviderModels(
    selectedAgent?.agent_type === "claude_code" &&
      selectedDraft?.claudeAuthMode === "custom"
      ? {
          protocol: "anthropic",
          baseUrl: selectedDraft.apiBaseUrl,
          apiKey: selectedDraft.apiKey,
          keyHeader: "bearer",
        }
      : selectedAgent?.agent_type === "claude_code" &&
          selectedDraft?.claudeAuthMode === "model_provider" &&
          selectedBoundProvider
        ? {
            protocol: modelsProtocolOf(selectedBoundProvider.protocol),
            baseUrl: selectedBoundProvider.baseUrl,
            providerId: selectedBoundProvider.provider.id,
            keyHeader: "bearer",
          }
        : null
  )
  // An OpenAI-compatible Cline provider's models, for its model field and the
  // models.json table.
  const clineProviderModels = useProviderModels(
    selectedAgent?.agent_type === "cline" &&
      selectedDraft?.clineProvider === CLINE_CUSTOM_MODEL_PROVIDER
      ? {
          protocol: "openai",
          baseUrl: selectedDraft.clineBaseUrl,
          apiKey: selectedDraft.clineApiKey,
        }
      : null
  )
  // A custom Grok endpoint's models, asked the way its backend talks: the
  // Anthropic Messages list for `messages`, the OpenAI one otherwise; xAI's
  // own API when the URL is left blank.
  const grokProviderModels = useProviderModels(
    selectedAgent?.agent_type === "grok" &&
      selectedDraft?.grokAuthMode === "custom"
      ? {
          protocol:
            selectedDraft.grokCustomApiBackend === "messages"
              ? "anthropic"
              : "openai",
          baseUrl:
            selectedDraft.grokCustomBaseUrl.trim() || GROK_DEFAULT_BASE_URL,
          apiKey: selectedDraft.grokCustomApiKey,
        }
      : null
  )
  // A custom Hermes endpoint's models (OpenAI-compatible), for its model
  // field. Hermes lists them in the composer itself, from the named provider
  // codeg writes the endpoint as.
  const hermesProviderModels = useProviderModels(
    selectedAgent?.agent_type === "hermes" &&
      selectedDraft?.hermesProvider === "custom"
      ? {
          protocol: "openai",
          baseUrl: selectedDraft.apiBaseUrl,
          apiKey: selectedDraft.apiKey,
        }
      : null
  )
  // The Gemini API's own models for a key-authenticated Gemini (a custom
  // endpoint, or Google's when no URL is set): suggestions for its model
  // field. Gemini CLI itself only ever offers its built-in list.
  const geminiProviderModels = useProviderModels(
    selectedAgent?.agent_type === "gemini" &&
      selectedDraft?.geminiAuthMode === "model_provider" &&
      selectedBoundProvider
      ? {
          protocol: modelsProtocolOf(selectedBoundProvider.protocol),
          baseUrl: selectedBoundProvider.baseUrl,
          providerId: selectedBoundProvider.provider.id,
        }
      : selectedAgent?.agent_type === "gemini" &&
          (selectedDraft?.geminiAuthMode === "custom" ||
            selectedDraft?.geminiAuthMode === "gemini_api_key")
        ? {
            protocol: "gemini",
            baseUrl:
              (selectedDraft.geminiAuthMode === "custom"
                ? selectedDraft.apiBaseUrl.trim()
                : "") || GEMINI_DEFAULT_API_BASE_URL,
            apiKey: selectedDraft.geminiApiKey,
          }
        : null
  )
  // The provider each agent was last bound to, remembered across auth-mode
  // changes. The auth-mode handlers drop `draft.modelProviderId` whenever the
  // mode leaves "model_provider", so that a save in another mode cannot
  // persist a binding. Without this memory, coming BACK to provider mode falls
  // through to the auto-select below, which had no record of the user's own
  // choice. See `providerToRebindTo`.
  const lastBoundProviderRef = useRef<Partial<Record<AgentType, number>>>({})

  const selectedNeedsModelProvider = useMemo(() => {
    if (!selectedDraft) return false
    if (!selectedAgent) return false
    const at = selectedAgent.agent_type
    if (at === "claude_code")
      return selectedDraft.claudeAuthMode === "model_provider"
    if (at === "codex") return selectedDraft.codexAuthMode === "model_provider"
    if (at === "gemini")
      return selectedDraft.geminiAuthMode === "model_provider"
    return false
  }, [selectedAgent, selectedDraft])

  const selectedMissingModelProvider =
    selectedNeedsModelProvider && selectedDraft?.modelProviderId == null
  const selectedConfigText = selectedDraft?.configText ?? ""
  // Inline validation for `writable_roots`: codex would accept a relative entry
  // and resolve it against CODEX_HOME, so it is surfaced before the save throws.
  const codexRelativeWritableRoot =
    selectedAgent?.agent_type === "codex" && selectedDraft
      ? firstRelativeWritableRoot(selectedDraft.codexWritableRootsText)
      : null
  const selectedHermesProviderOption =
    selectedAgent?.agent_type === "hermes" && selectedDraft
      ? (HERMES_PROVIDERS.find((p) => p.id === selectedDraft.hermesProvider) ??
        null)
      : null
  const hermesCanUseNativeSetup =
    isDesktop() && getActiveRemoteConnectionId() === null
  const selectedOpenCodeConfig = useMemo(() => {
    if (selectedAgentKind !== "open_code" || !locale) return null
    return extractOpenCodeConfigValues(selectedConfigText)
  }, [locale, selectedAgentKind, selectedConfigText])
  const openCodeConnected = useMemo(() => {
    if (selectedAgentKind !== "open_code") return []
    return buildConnectedProviders({
      config: parseJsoncObject(selectedConfigText).value ?? {},
      integrations: openCodeIntegrations,
      catalog: openCodeCatalog,
    })
  }, [
    selectedAgentKind,
    selectedConfigText,
    openCodeIntegrations,
    openCodeCatalog,
  ])
  const openCodeModelOptions = useMemo(
    () =>
      buildConnectedModelOptions({
        connected: openCodeConnected,
        catalog: openCodeCatalog,
      }),
    [openCodeConnected, openCodeCatalog]
  )
  const openCodeCatalogIds = useMemo(
    () => new Set(openCodeCatalog.map((p) => p.id)),
    [openCodeCatalog]
  )
  // Split connected providers into two single-purpose surfaces:
  //  - models.dev providers OpenCode is connected to (a stored credential or
  //    an environment variable) → top list
  //  - custom endpoints (a provider block NOT in the catalog) → the bottom
  //    "custom provider" editor.
  // The discriminator is `hasConfigBlock && !inCatalog`, so a credential-only
  // models.dev provider (no block) stays in the top list even if the catalog
  // fails to load — it can never be misfiled as custom and vanish.
  const openCodeWellKnownConnected = useMemo(
    () => openCodeConnected.filter((p) => !(p.hasConfigBlock && !p.inCatalog)),
    [openCodeConnected]
  )
  const openCodeCustomProviderIds = useMemo(
    () =>
      (selectedOpenCodeConfig?.providerIds ?? []).filter(
        (id) => !openCodeCatalogIds.has(id)
      ),
    [selectedOpenCodeConfig, openCodeCatalogIds]
  )
  const openCodeConnectedById = useMemo(
    () => new Map(openCodeConnected.map((p) => [p.id, p])),
    [openCodeConnected]
  )
  // OpenCode is asked for its integrations (providers and how each is
  // connected) once it is installed: the credentials live in its own store, so
  // the binary is what reads them. The ref dedupes like the catalog's below;
  // a failed load is retried by the panel's refresh and after an install.
  const selectedOpenCodeInstalled =
    selectedAgentKind === "open_code" &&
    Boolean(selectedAgent?.installed_version)
  const loadOpenCodeIntegrations = useCallback(async () => {
    openCodeIntegrationsRequestedRef.current = true
    setOpenCodeIntegrationsLoading(true)
    try {
      const list = await opencodeListIntegrations()
      setOpenCodeIntegrations(list)
      setOpenCodeIntegrationsError(null)
    } catch (err) {
      console.error("[Settings] opencode integrations load failed:", err)
      openCodeIntegrationsRequestedRef.current = false
      setOpenCodeIntegrationsError(toErrorMessage(err))
    } finally {
      setOpenCodeIntegrationsLoading(false)
    }
  }, [])
  useEffect(() => {
    if (!selectedOpenCodeInstalled) return
    if (openCodeIntegrationsRequestedRef.current) return
    void loadOpenCodeIntegrations()
  }, [selectedOpenCodeInstalled, loadOpenCodeIntegrations])
  // Lazily load the models.dev catalog the first time an OpenCode agent is
  // viewed. Backend resolves live → cache → bundled snapshot, so this never
  // hard-fails; on error we keep an empty catalog (custom-only flow) and allow
  // a retry the next time OpenCode is selected. The ref dedupes so we depend
  // only on `selectedAgentKind` — depending on the loading flag we set here
  // would re-run the effect and cancel its own in-flight request.
  useEffect(() => {
    if (selectedAgentKind !== "open_code") return
    if (openCodeCatalogRequestedRef.current) return
    openCodeCatalogRequestedRef.current = true
    setOpenCodeCatalogLoading(true)
    opencodeProviderCatalog()
      .then((list) => {
        setOpenCodeCatalog(list)
      })
      .catch((err) => {
        console.error("[Settings] opencode catalog load failed:", err)
        openCodeCatalogRequestedRef.current = false
      })
      .finally(() => {
        setOpenCodeCatalogLoading(false)
        setOpenCodeCatalogReady(true)
      })
  }, [selectedAgentKind])

  const selectedLatestRelease =
    selectedAgent && visitLatestRelease?.agentType === selectedAgent.agent_type
      ? visitLatestRelease.release
      : null

  const selectedChecks = useMemo(() => {
    if (!selectedAgent || !locale) return []
    const instance = formatAgentInstanceId(selectedAgent.agent_type)
    return getAgentChecks(
      selectedAgent,
      selectedCurrent,
      selectedLatestRelease,
      ownCliCopy(readiness.snapshots.find((item) => item.instance === instance))
    )
  }, [
    locale,
    readiness.snapshots,
    selectedAgent,
    selectedCurrent,
    selectedLatestRelease,
  ])

  // Seeds the fold state once per check: a check keeps the state it was first
  // seen with even if its status changes later, so this cannot be derived.
  useEffect(() => {
    if (!selectedAgent || selectedChecks.length === 0) return
    // eslint-disable-next-line react-hooks/set-state-in-effect -- one-time seeding of per-check defaults, see above
    setExpandedChecks((prev) => {
      let next = prev
      for (const check of selectedChecks) {
        const key = `${selectedAgent.agent_type}:${check.check_id}`
        if (typeof next[key] !== "undefined") continue
        if (next === prev) next = { ...prev }
        next[key] = check.status !== "pass"
      }
      return next
    })
  }, [selectedAgent, selectedChecks])

  // A passing Version Status card starts folded, and the unreviewed latest
  // release arrives a moment after it, so unfold the card for the offer. A card
  // the user has folded or unfolded by hand is left as they set it.
  useEffect(() => {
    if (!selectedAgent) return
    const offered = selectedChecks.some(
      (check) =>
        check.check_id === "version_status" &&
        check.footerFixes?.some((fix) => fix.kind === "upgrade_latest")
    )
    if (!offered) return
    const key = `${selectedAgent.agent_type}:version_status`
    if (userToggledChecksRef.current.has(key)) return
    setExpandedChecks((prev) => (prev[key] ? prev : { ...prev, [key]: true }))
  }, [selectedAgent, selectedChecks])

  // Drop an expanded / pending-delete provider once it is no longer in the
  // selected OpenCode config. Adjusted during render (each check clears its
  // own condition, so it settles in one extra pass) rather than in an effect.
  if (
    openCodeProviderId &&
    !selectedOpenCodeConfig?.providerIds.includes(openCodeProviderId)
  ) {
    setOpenCodeProviderId("")
  }
  if (
    openCodeDeleteProviderId &&
    !selectedOpenCodeConfig?.providerIds.includes(openCodeDeleteProviderId)
  ) {
    setOpenCodeDeleteProviderId(null)
  }

  const updateSelectedDraft = useCallback(
    (updater: (current: AgentDraft) => AgentDraft) => {
      if (!selectedAgent || !selectedDraft) return
      const agentType = selectedAgent.agent_type
      setDraftState((state) => {
        const current = state.drafts[agentType] ?? selectedDraft
        return {
          drafts: { ...state.drafts, [agentType]: updater(current) },
          // A draft first edited here was built from the saved settings:
          // that is its saved copy.
          saved: state.saved[agentType]
            ? state.saved
            : { ...state.saved, [agentType]: current },
        }
      })
    },
    [selectedAgent, selectedDraft]
  )

  /** Moves an agent's saved copy to what was just stored. */
  const markDraftSaved = useCallback(
    (agentType: AgentType, update: (saved: AgentDraft) => AgentDraft) => {
      setDraftState((state) => {
        const saved = state.saved[agentType] ?? state.drafts[agentType]
        if (!saved) return state
        return {
          ...state,
          saved: { ...state.saved, [agentType]: update(saved) },
        }
      })
    },
    []
  )

  /** A save's own follow-up to the draft (a normalized text, a written
   *  default): applied to the saved copy too, since it is what was stored. */
  const updateDraftAndSaved = useCallback(
    (agentType: AgentType, updater: (current: AgentDraft) => AgentDraft) => {
      setDraftState((state) => {
        const draft = state.drafts[agentType]
        const saved = state.saved[agentType]
        return {
          drafts: draft
            ? { ...state.drafts, [agentType]: updater(draft) }
            : state.drafts,
          saved: saved
            ? { ...state.saved, [agentType]: updater(saved) }
            : state.saved,
        }
      })
    },
    []
  )

  const agentDirty = (agentType: AgentType): boolean => {
    const draft = drafts[agentType]
    return draft ? draftChanged(draft, draftState.saved[agentType]) : false
  }

  /** Puts the agent's draft back to what is saved. */
  const discardAgentDraft = useCallback(
    (agentType: AgentType) => {
      const draft = draftState.drafts[agentType]
      if (!draft) return
      const restored = discardDraft(draft, draftState.saved[agentType])
      setDraftState((state) => ({
        ...state,
        drafts: { ...state.drafts, [agentType]: restored },
      }))
      setConfigErrors((prev) => ({
        ...prev,
        [agentType]:
          agentType === "open_code"
            ? parseJsoncObject(restored.configText).error
            : parseConfigJsonText(restored.configText).error,
      }))
    },
    [draftState]
  )

  const handleConfigTextChange = useCallback(
    (nextText: string) => {
      if (!selectedAgent || !selectedDraft) return
      // OpenCode reads its config as JSONC; the rest read strict JSON.
      const parseResult =
        selectedAgent.agent_type === "open_code"
          ? { error: parseJsoncObject(nextText).error }
          : parseConfigJsonText(nextText)
      setConfigErrors((prev) => ({
        ...prev,
        [selectedAgent.agent_type]: parseResult.error,
      }))

      if (parseResult.error) {
        updateSelectedDraft((current) => ({
          ...current,
          configText: nextText,
        }))
        return
      }

      if (selectedAgent.agent_type === "open_code") {
        const openCode = extractOpenCodeConfigValues(nextText)
        updateSelectedDraft((current) => ({
          ...current,
          configText: nextText,
          model: openCode.model,
        }))
        return
      }

      if (selectedAgent.agent_type === "cline") {
        const cline = extractClineImportantValues(nextText)
        updateSelectedDraft((current) => ({
          ...current,
          configText: nextText,
          clineProvider: cline.provider,
          clineApiKey: cline.apiKey,
          clineModel: cline.model,
          clineBaseUrl: cline.baseUrl,
          // Text that names no table says nothing about the one loaded: the
          // list keeps it, so a later pick edits the whole table rather than
          // replacing it with the pick alone.
          clineModels: cline.models ?? current.clineModels,
        }))
        return
      }

      const important = extractImportantConfigValues(
        selectedAgent.agent_type,
        parseEnvText(selectedDraft.envText),
        nextText
      )
      const geminiImportant =
        selectedAgent.agent_type === "gemini"
          ? extractGeminiImportantValues(
              parseEnvText(selectedDraft.envText),
              nextText
            )
          : null
      updateSelectedDraft((current) => ({
        ...current,
        configText: nextText,
        apiBaseUrl: geminiImportant
          ? geminiImportant.apiBaseUrl
          : important.apiBaseUrl,
        apiKey: important.apiKey,
        model: geminiImportant ? geminiImportant.model : important.model,
        geminiAuthMode: geminiImportant
          ? geminiImportant.authMode
          : current.geminiAuthMode,
        geminiApiKey: geminiImportant
          ? geminiImportant.geminiApiKey
          : current.geminiApiKey,
        googleApiKey: geminiImportant
          ? geminiImportant.googleApiKey
          : current.googleApiKey,
        googleCloudProject: geminiImportant
          ? geminiImportant.googleCloudProject
          : current.googleCloudProject,
        googleCloudLocation: geminiImportant
          ? geminiImportant.googleCloudLocation
          : current.googleCloudLocation,
        googleApplicationCredentials: geminiImportant
          ? geminiImportant.googleApplicationCredentials
          : current.googleApplicationCredentials,
        // Bound, the model fields are the binding's: the native config is
        // rewritten from them on save, so its model keys are not read back.
        ...(current.claudeAuthMode === "model_provider" &&
        current.modelProviderId != null
          ? {}
          : {
              claudeMainModel: important.claudeMainModel,
              claudeReasoningModel: important.claudeReasoningModel,
              claudeDefaultHaikuModel: important.claudeDefaultHaikuModel,
              claudeDefaultSonnetModel: important.claudeDefaultSonnetModel,
              claudeDefaultOpusModel: important.claudeDefaultOpusModel,
              claudeDefaultFableModel: important.claudeDefaultFableModel,
              claudeCustomModelOption: important.claudeCustomModelOption,
              claudeCustomModelOptionName:
                important.claudeCustomModelOptionName,
              claudeCustomModelOptionDescription:
                important.claudeCustomModelOptionDescription,
            }),
        claudeSendAttributionHeader: important.claudeSendAttributionHeader,
        claudeDisableNonessentialTraffic:
          important.claudeDisableNonessentialTraffic,
        claudeGatewayDiscovery: important.claudeGatewayDiscovery,
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleImportantConfigChange = useCallback(
    (key: ImportantConfigKey, value: string) => {
      if (!selectedAgent || !selectedDraft) return
      const nextDraft = applyImportantFieldToDraft(selectedDraft, key, value)
      const nextJson = patchImportantConfigText(
        selectedAgent.agent_type,
        selectedDraft.configText,
        buildImportantPatchFromDraft(nextDraft)
      )
      if (nextJson.recoveredFromInvalid) {
        toast.warning(t("warnings.nativeJsonRecoveredStructured"))
      }
      setConfigErrors((prev) => ({
        ...prev,
        [selectedAgent.agent_type]: null,
      }))
      updateSelectedDraft((current) => {
        const nextCurrent = applyImportantFieldToDraft(current, key, value)
        return {
          ...nextCurrent,
          envText: patchEnvByImportantKey(
            selectedAgent.agent_type,
            current.envText,
            key,
            value
          ),
          configText: nextJson.configText,
        }
      })
    },
    [selectedAgent, selectedDraft, t, updateSelectedDraft]
  )

  // Toggle a Claude Code hardening flag: write the explicit "1"/"0" value into
  // the native config's `env` (and the DB env overlay in lockstep).
  const handleClaudeEnvFlagChange = useCallback(
    (
      field: "claudeSendAttributionHeader" | "claudeDisableNonessentialTraffic",
      envKey: string,
      enabled: boolean
    ) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "claude_code"
      )
        return
      const value = enabled ? CLAUDE_ENV_FLAG_ON : CLAUDE_ENV_FLAG_OFF
      const next = setClaudeEnvFlagInConfigText(
        selectedDraft.configText,
        envKey,
        value
      )
      if (next.recoveredFromInvalid) {
        toast.warning(t("warnings.nativeJsonRecoveredStructured"))
      }
      setConfigErrors((prev) => ({
        ...prev,
        [selectedAgent.agent_type]: null,
      }))
      updateSelectedDraft((current) => ({
        ...current,
        [field]: enabled,
        // The backend folds native `config.env` into `agent.env`, so keep the
        // DB env overlay (envText) in lockstep — otherwise persistEnv would
        // re-persist a stale value from the overlay. Mirrors
        // handleImportantConfigChange's dual configText + envText write.
        envText: patchEnvText(current.envText, { [envKey]: value }),
        configText: next.configText,
      }))
    },
    [selectedAgent, selectedDraft, t, updateSelectedDraft]
  )

  // Claude reads the gateway discovery switch as set-or-not, so turning it off
  // removes the key from the native config `env` and the DB env overlay.
  const handleClaudeGatewayDiscoveryChange = useCallback(
    (enabled: boolean) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "claude_code"
      )
        return
      const next = setClaudeEnvFlagInConfigText(
        selectedDraft.configText,
        CLAUDE_GATEWAY_DISCOVERY_ENV_KEY,
        enabled ? CLAUDE_ENV_FLAG_ON : null
      )
      if (next.recoveredFromInvalid) {
        toast.warning(t("warnings.nativeJsonRecoveredStructured"))
      }
      setConfigErrors((prev) => ({
        ...prev,
        [selectedAgent.agent_type]: null,
      }))
      updateSelectedDraft((current) => ({
        ...current,
        claudeGatewayDiscovery: enabled,
        envText: patchEnvText(current.envText, {
          [CLAUDE_GATEWAY_DISCOVERY_ENV_KEY]: enabled ? CLAUDE_ENV_FLAG_ON : "",
        }),
        configText: next.configText,
      }))
    },
    [selectedAgent, selectedDraft, t, updateSelectedDraft]
  )

  // The cache switches live in the native config text itself (top-level keys,
  // no env mirror), so they need nothing in the draft beyond `configText`.
  const handleClaudePromptCacheTtlChange = useCallback(
    (key: ClaudePromptCacheTtlKey, enabled: boolean) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "claude_code"
      )
        return
      updateSelectedDraft((current) => {
        const configText = setClaudePromptCacheTtlInConfigText(
          current.configText,
          key,
          enabled
        )
        return configText === null ? current : { ...current, configText }
      })
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleGrokAuthModeChange = useCallback(
    (nextMode: GrokAuthMethod) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "grok"
      )
        return
      // Record the method knob in env; on subscription strip XAI_API_KEY so the
      // editable env can't override the `grok login` credential (the launch path
      // enforces the same via apply_grok_env_policy). Clearing the draft apiKey
      // keeps the now-hidden key input from resurrecting a stale value.
      updateSelectedDraft((current) => ({
        ...current,
        grokAuthMode: nextMode,
        apiKey: nextMode === "subscription" ? "" : current.apiKey,
        envText: patchEnvText(current.envText, {
          GROK_AUTH_MODE: nextMode,
          ...(nextMode === "subscription" ? { XAI_API_KEY: "" } : {}),
        }),
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleClaudeAuthModeChange = useCallback(
    (nextMode: ClaudeAuthMode) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "claude_code"
      )
        return

      const keys = importantEnvKeysByAgent("claude_code")
      const allEnvKeys = [...keys.apiBaseUrl, ...keys.apiKey]

      if (nextMode === "official_subscription") {
        // Clear API URL/API Key from env and config
        const envPatch: Record<string, string> = {}
        for (const k of allEnvKeys) envPatch[k] = ""
        // Build clean display config (remove null keys)
        const parsed = parseConfigJsonText(selectedDraft.configText)
        const config: Record<string, unknown> = parsed.error
          ? {}
          : { ...parsed.config }
        delete config.apiBaseUrl
        delete config.apiKey
        if (config.env && typeof config.env === "object") {
          const cfgEnv = { ...(config.env as Record<string, unknown>) }
          for (const k of allEnvKeys) delete cfgEnv[k]
          if (Object.keys(cfgEnv).length > 0) {
            config.env = cfgEnv
          } else {
            delete config.env
          }
        }
        const nextConfigText =
          Object.keys(config).length > 0 ? JSON.stringify(config, null, 2) : ""
        setConfigErrors((prev) => ({
          ...prev,
          [selectedAgent.agent_type]: null,
        }))
        updateSelectedDraft((current) => ({
          ...current,
          claudeAuthMode: nextMode,
          modelProviderId: null,
          apiBaseUrl: "",
          apiKey: "",
          envText: patchEnvText(current.envText, envPatch),
          configText: nextConfigText,
        }))
        return
      }

      // "custom" or "model_provider" — keep existing values, just switch mode
      updateSelectedDraft((current) => ({
        ...current,
        claudeAuthMode: nextMode,
        modelProviderId:
          nextMode === "model_provider" ? current.modelProviderId : null,
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  // Binding a provider brings its URL (for the format the agent talks it in)
  // and its key into the draft. The agent's model settings stay as they are:
  // they belong to the binding, not to the provider, and are saved with it.
  const handleModelProviderSelect = useCallback(
    (providerIdStr: string) => {
      if (!selectedAgent || !selectedDraft) return
      const providerId = providerIdStr ? Number(providerIdStr) : null
      if (providerId != null) {
        lastBoundProviderRef.current[selectedAgent.agent_type] = providerId
      }
      const provider = providerId
        ? modelProviders.find((p) => p.id === providerId)
        : null
      const agentType = selectedAgent.agent_type
      const protocol = effectiveProtocol(
        agentType,
        provider,
        selectedDraft.modelProviderProtocol
      )
      const apiUrl = (provider && endpointUrl(provider, protocol)) ?? ""
      const apiKey = provider?.api_key ?? ""

      if (agentType === "claude_code") {
        const nextConfigJson = patchImportantConfigText(
          agentType,
          selectedDraft.configText,
          {
            apiBaseUrl: apiUrl,
            apiKey,
            model: selectedDraft.model,
            claudeMainModel: selectedDraft.claudeMainModel,
            claudeReasoningModel: selectedDraft.claudeReasoningModel,
            claudeDefaultHaikuModel: selectedDraft.claudeDefaultHaikuModel,
            claudeDefaultSonnetModel: selectedDraft.claudeDefaultSonnetModel,
            claudeDefaultOpusModel: selectedDraft.claudeDefaultOpusModel,
            claudeDefaultFableModel: selectedDraft.claudeDefaultFableModel,
            claudeCustomModelOption: selectedDraft.claudeCustomModelOption,
            claudeCustomModelOptionName:
              selectedDraft.claudeCustomModelOptionName,
            claudeCustomModelOptionDescription:
              selectedDraft.claudeCustomModelOptionDescription,
          }
        )
        setConfigErrors((prev) => ({
          ...prev,
          [agentType]: null,
        }))
        updateSelectedDraft((current) => {
          let nextEnvText = patchEnvByImportantKey(
            agentType,
            current.envText,
            "apiBaseUrl",
            apiUrl
          )
          nextEnvText = patchEnvByImportantKey(
            agentType,
            nextEnvText,
            "apiKey",
            apiKey
          )
          return {
            ...current,
            modelProviderId: providerId,
            modelProviderProtocol: protocol,
            apiBaseUrl: apiUrl,
            apiKey,
            envText: nextEnvText,
            configText: nextConfigJson.configText,
          }
        })
      } else if (agentType === "codex") {
        // The save publishes what the binding makes — the catalog,
        // `model_catalog_json`, root `model` — from the provider's endpoint
        // and the binding's list; the draft only mirrors the endpoint.
        const nextAuthPatch = patchCodexAuthJsonText(
          selectedDraft.codexAuthJsonText,
          { apiKey, authMode: null }
        )
        const nextAuthJsonText = nextAuthPatch.authJsonText
        const nextConfigTomlText = patchCodexConfigTomlText(
          selectedDraft.codexConfigTomlText,
          {
            modelProvider: CODEX_DEFAULT_MODEL_PROVIDER,
            apiBaseUrl: apiUrl,
          }
        )
        const synced = extractCodexImportantValues(
          nextAuthJsonText,
          nextConfigTomlText
        )
        updateSelectedDraft((current) => ({
          ...current,
          modelProviderId: providerId,
          modelProviderProtocol: protocol,
          apiBaseUrl: apiUrl,
          apiKey,
          // A list URL set for another endpoint would be fetched with this
          // provider's key; the list comes from this one's own URL instead.
          codexModelList:
            current.modelProviderId !== providerId &&
            current.codexModelList.catalog?.url
              ? {
                  ...current.codexModelList,
                  catalog: {
                    ...current.codexModelList.catalog,
                    url: undefined,
                  },
                }
              : current.codexModelList,
          codexAuthJsonText: nextAuthJsonText,
          codexConfigTomlText: nextConfigTomlText,
          codexModelProvider: CODEX_DEFAULT_MODEL_PROVIDER,
          codexProviderOptions: synced.providerOptions,
          envText: patchEnvText(current.envText, {
            OPENAI_API_KEY: apiKey,
            OPENAI_BASE_URL: apiUrl,
          }),
        }))
      } else if (agentType === "gemini") {
        const nextConfigJson = patchGeminiConfigText(selectedDraft.configText, {
          apiBaseUrl: apiUrl,
          geminiApiKey: apiKey,
        })
        setConfigErrors((prev) => ({
          ...prev,
          [agentType]: null,
        }))
        updateSelectedDraft((current) => ({
          ...current,
          modelProviderId: providerId,
          modelProviderProtocol: protocol,
          apiBaseUrl: apiUrl,
          apiKey,
          geminiApiKey: apiKey,
          envText: patchGeminiEnvText(current.envText, {
            apiBaseUrl: apiUrl,
            geminiApiKey: apiKey,
          }),
          configText: nextConfigJson.configText,
        }))
      } else {
        updateSelectedDraft((current) => ({
          ...current,
          modelProviderId: providerId,
          modelProviderProtocol: protocol,
        }))
      }
    },
    [selectedAgent, selectedDraft, modelProviders, updateSelectedDraft]
  )

  // Auto-select a provider when the user switches an agent to
  // "model_provider" auth mode and the draft holds no binding. If the list is
  // empty, the existing "noModelProviderAvailable" hint handles the empty
  // state. The user's own last pick (then the saved binding) wins over the head
  // of the list, because an auth-mode round trip lands here too and rebinding
  // to whichever provider happens to be first copies ITS model names over the
  // one the user was actually on.
  useEffect(() => {
    if (!selectedNeedsModelProvider) return
    if (selectedDraft?.modelProviderId != null) return
    if (!selectedAgent) return
    const target = providerToRebindTo(
      selectedModelProviders,
      lastBoundProviderRef.current[selectedAgent.agent_type],
      selectedAgent.model_provider_id
    )
    if (!target) return
    handleModelProviderSelect(String(target.id))
  }, [
    selectedAgent,
    selectedNeedsModelProvider,
    selectedDraft?.modelProviderId,
    selectedModelProviders,
    handleModelProviderSelect,
  ])

  const handleGeminiFieldChange = useCallback(
    (
      key:
        | "apiBaseUrl"
        | "model"
        | "geminiApiKey"
        | "googleApiKey"
        | "googleCloudProject"
        | "googleCloudLocation"
        | "googleApplicationCredentials",
      value: string
    ) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "gemini"
      )
        return

      const nextValues = {
        authMode: selectedDraft.geminiAuthMode,
        apiBaseUrl: selectedDraft.apiBaseUrl,
        geminiApiKey: selectedDraft.geminiApiKey,
        googleApiKey: selectedDraft.googleApiKey,
        googleCloudProject: selectedDraft.googleCloudProject,
        googleCloudLocation: selectedDraft.googleCloudLocation,
        googleApplicationCredentials:
          selectedDraft.googleApplicationCredentials,
        model: selectedDraft.model,
      }
      nextValues[key] = value
      const normalizedValues = patchGeminiAuthMode(
        nextValues,
        nextValues.authMode
      )

      const nextConfig = patchGeminiConfigText(selectedDraft.configText, {
        apiBaseUrl: normalizedValues.apiBaseUrl,
        model: normalizedValues.model,
        geminiApiKey: normalizedValues.geminiApiKey,
        googleApiKey: normalizedValues.googleApiKey,
        googleCloudProject: normalizedValues.googleCloudProject,
        googleCloudLocation: normalizedValues.googleCloudLocation,
        googleApplicationCredentials:
          normalizedValues.googleApplicationCredentials,
      })
      if (nextConfig.recoveredFromInvalid) {
        toast.warning(t("warnings.nativeJsonRecoveredStructured"))
      }
      setConfigErrors((prev) => ({
        ...prev,
        [selectedAgent.agent_type]: null,
      }))

      updateSelectedDraft((current) => {
        const nextEnvText = patchGeminiEnvText(current.envText, {
          apiBaseUrl: normalizedValues.apiBaseUrl,
          model: normalizedValues.model,
          geminiApiKey: normalizedValues.geminiApiKey,
          googleApiKey: normalizedValues.googleApiKey,
          googleCloudProject: normalizedValues.googleCloudProject,
          googleCloudLocation: normalizedValues.googleCloudLocation,
          googleApplicationCredentials:
            normalizedValues.googleApplicationCredentials,
        })
        return {
          ...current,
          apiBaseUrl: normalizedValues.apiBaseUrl,
          model: normalizedValues.model,
          apiKey:
            normalizedValues.geminiApiKey || normalizedValues.googleApiKey,
          geminiAuthMode: normalizedValues.authMode,
          geminiApiKey: normalizedValues.geminiApiKey,
          googleApiKey: normalizedValues.googleApiKey,
          googleCloudProject: normalizedValues.googleCloudProject,
          googleCloudLocation: normalizedValues.googleCloudLocation,
          googleApplicationCredentials:
            normalizedValues.googleApplicationCredentials,
          envText: nextEnvText,
          configText: nextConfig.configText,
        }
      })
    },
    [selectedAgent, selectedDraft, t, updateSelectedDraft]
  )

  const handleGeminiAuthModeChange = useCallback(
    (nextMode: GeminiAuthMode) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "gemini"
      )
        return

      if (nextMode === "model_provider") {
        // Keep existing values; provider selection will fill API URL/Key
        updateSelectedDraft((current) => ({
          ...current,
          geminiAuthMode: nextMode,
          modelProviderId: current.modelProviderId,
        }))
        return
      }

      const patched = patchGeminiAuthMode(
        {
          authMode: selectedDraft.geminiAuthMode,
          apiBaseUrl: selectedDraft.apiBaseUrl,
          geminiApiKey: selectedDraft.geminiApiKey,
          googleApiKey: selectedDraft.googleApiKey,
          googleCloudProject: selectedDraft.googleCloudProject,
          googleCloudLocation: selectedDraft.googleCloudLocation,
          googleApplicationCredentials:
            selectedDraft.googleApplicationCredentials,
          model: selectedDraft.model,
        },
        nextMode
      )

      const nextConfig = patchGeminiConfigText(selectedDraft.configText, {
        apiBaseUrl: patched.apiBaseUrl,
        model: patched.model,
        geminiApiKey: patched.geminiApiKey,
        googleApiKey: patched.googleApiKey,
        googleCloudProject: patched.googleCloudProject,
        googleCloudLocation: patched.googleCloudLocation,
        googleApplicationCredentials: patched.googleApplicationCredentials,
      })
      if (nextConfig.recoveredFromInvalid) {
        toast.warning(t("warnings.nativeJsonRecoveredStructured"))
      }
      setConfigErrors((prev) => ({
        ...prev,
        [selectedAgent.agent_type]: null,
      }))

      updateSelectedDraft((current) => ({
        ...current,
        geminiAuthMode: patched.authMode,
        modelProviderId: null,
        apiBaseUrl: patched.apiBaseUrl,
        apiKey: patched.geminiApiKey || patched.googleApiKey,
        geminiApiKey: patched.geminiApiKey,
        googleApiKey: patched.googleApiKey,
        googleCloudProject: patched.googleCloudProject,
        googleCloudLocation: patched.googleCloudLocation,
        googleApplicationCredentials: patched.googleApplicationCredentials,
        envText: patchGeminiEnvText(current.envText, {
          apiBaseUrl: patched.apiBaseUrl,
          model: patched.model,
          geminiApiKey: patched.geminiApiKey,
          googleApiKey: patched.googleApiKey,
          googleCloudProject: patched.googleCloudProject,
          googleCloudLocation: patched.googleCloudLocation,
          googleApplicationCredentials: patched.googleApplicationCredentials,
        }),
        configText: nextConfig.configText,
      }))
    },
    [selectedAgent, selectedDraft, t, updateSelectedDraft]
  )

  const handleOpenClawFieldChange = useCallback(
    (
      key: "openClawGatewayUrl" | "openClawGatewayToken" | "openClawSessionKey",
      value: string
    ) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "open_claw"
      )
        return

      const envKeyMap: Record<string, string> = {
        openClawGatewayUrl: OPENCLAW_ENV_KEYS.gatewayUrl,
        openClawGatewayToken: OPENCLAW_ENV_KEYS.gatewayToken,
        openClawSessionKey: OPENCLAW_ENV_KEYS.sessionKey,
      }

      updateSelectedDraft((current) => ({
        ...current,
        [key]: value,
        envText: patchEnvText(current.envText, {
          [envKeyMap[key]]: value,
        }),
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleHermesFieldChange = useCallback(
    (
      key:
        | "hermesProvider"
        | "apiKey"
        | "model"
        | "apiBaseUrl"
        | "hermesConfigYaml",
      value: string
    ) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "hermes"
      )
        return
      updateSelectedDraft((current) => {
        if (key !== "hermesProvider") {
          return { ...current, [key]: value }
        }
        // Switching provider: the projection only carries the *configured*
        // provider's key, so restore it when returning to that provider and
        // clear otherwise — never carry one provider's secret into another's
        // env var. An empty key field then means "leave the stored key as-is".
        const projected = parseHermesConfig(
          typeof selectedAgent.config_json === "string"
            ? selectedAgent.config_json
            : ""
        )
        const sameAsConfigured = value === projected.provider
        return {
          ...current,
          hermesProvider: value,
          apiKey: sameAsConfigured ? projected.apiKey : "",
          apiBaseUrl: sameAsConfigured ? projected.baseUrl : "",
        }
      })
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleSaveHermesConfig = useCallback(
    async (mode: "structured" | "raw"): Promise<boolean> => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "hermes"
      )
        return false
      const agentType = selectedAgent.agent_type
      const draft = selectedDraft
      const providerOption = HERMES_PROVIDERS.find(
        (p) => p.id === draft.hermesProvider
      )
      setSavingConfig((prev) => ({ ...prev, [agentType]: true }))
      try {
        await acpUpdateHermesConfig(
          mode === "raw"
            ? {
                provider: draft.hermesProvider,
                rawConfigYaml: draft.hermesConfigYaml,
              }
            : {
                provider: draft.hermesProvider,
                // Blank key, or a provider with no key field (OAuth / AWS) →
                // null → backend leaves the stored ~/.hermes/.env value
                // untouched (so switching providers can't wipe it).
                apiKey:
                  providerOption?.kind !== "apiKey" || !draft.apiKey.trim()
                    ? null
                    : draft.apiKey,
                model: draft.model,
                baseUrl: providerOption?.needsBaseUrl ? draft.apiBaseUrl : null,
              }
        )
        await refreshAgents()
        // Drop the draft so it rebuilds from the freshly-persisted projection —
        // otherwise the *other* mode (structured fields vs. raw config.yaml)
        // keeps stale content and a later save could overwrite this one.
        setDraftState((state) => {
          const drafts = { ...state.drafts }
          const saved = { ...state.saved }
          delete drafts[agentType]
          delete saved[agentType]
          return { drafts, saved }
        })
        toast.success(t("toasts.hermesSaved"), {
          description: t("toasts.configSavedHint"),
        })
        return true
      } catch (err) {
        console.error("[Settings] save hermes config failed:", err)
        toast.error(t("toasts.saveHermesFailed"), {
          description: toErrorMessage(err),
        })
        return false
      } finally {
        setSavingConfig((prev) => ({ ...prev, [agentType]: false }))
      }
    },
    [selectedAgent, selectedDraft, refreshAgents, t]
  )

  // Hermes's interactive setup (`--setup` / `hermes model`) needs a real TTY +
  // browser, so launch it in an external OS terminal on local desktop (the
  // backend builds the exact command). Fall back to copying the displayed
  // command (web / remote, or if the launch fails).
  const runHermesSetupCommand = useCallback(
    async (kind: "setup" | "model", displayCommand: string) => {
      const native = isDesktop() && getActiveRemoteConnectionId() === null
      if (native) {
        try {
          await acpOpenHermesSetupTerminal(kind)
          return
        } catch (err) {
          console.error("[Settings] open hermes setup terminal failed:", err)
        }
      }
      if (displayCommand) {
        const ok = await copyTextToClipboard(displayCommand)
        if (ok) toast.success(t("hermes.commandCopied"))
      }
    },
    [t]
  )

  const handleRevealHermesHome = useCallback(async () => {
    try {
      await acpRevealHermesHome()
    } catch (err) {
      console.error("[Settings] reveal hermes home failed:", err)
      toast.error(toErrorMessage(err))
    }
  }, [])

  const handleClineFieldChange = useCallback(
    (
      key:
        | "clineProvider"
        | "clineApiKey"
        | "clineModel"
        | "clineBaseUrl"
        | "clineModels",
      value: string | string[]
    ) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "cline"
      )
        return

      updateSelectedDraft((current) => {
        const next = { ...current, [key]: value }
        // Rebuild config_json from Cline draft fields
        const config: Record<string, unknown> = {}
        config.apiProvider = next.clineProvider
        if (next.clineApiKey.trim()) config.apiKey = next.clineApiKey.trim()
        if (next.clineModel.trim()) config.model = next.clineModel.trim()
        if (next.clineBaseUrl.trim())
          config.apiBaseUrl = next.clineBaseUrl.trim()
        // Only an OpenAI-compatible provider's models come from the table.
        if (
          next.clineProvider === CLINE_CUSTOM_MODEL_PROVIDER &&
          next.clineModels !== null
        )
          config.models = next.clineModels
        next.configText = JSON.stringify(config, null, 2)
        return next
      })
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleOpenCodeConfigPatch = useCallback(
    (mutator: (config: Record<string, unknown>) => void): string | null => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "open_code"
      )
        return null
      const next = patchOpenCodeConfigText(selectedDraft.configText, mutator)
      if (next.error) {
        toast.error(t("errors.openCodeConfigUnreadable"), {
          description: next.error,
        })
        return null
      }
      setConfigErrors((prev) => ({
        ...prev,
        [selectedAgent.agent_type]: null,
      }))
      const parsed = extractOpenCodeConfigValues(next.configText)
      updateSelectedDraft((current) => ({
        ...current,
        configText: next.configText,
        model: parsed.model,
      }))
      return next.configText
    },
    [selectedAgent, selectedDraft, t, updateSelectedDraft]
  )

  const handleOpenCodeFieldChange = useCallback(
    (key: "model" | "small_model", value: string) => {
      handleOpenCodeConfigPatch((config) => {
        if (key === "model") setMainModel(config, value)
        else setSmallModel(config, value)
      })
    },
    [handleOpenCodeConfigPatch]
  )

  // Apply a config change and save it right away, for the actions that go
  // with an immediate credential change (connect, disconnect, delete) and the
  // enable switch. Throws when the change cannot be made or saved.
  const persistOpenCodeConfigNow = useCallback(
    async (mutator: (config: Record<string, unknown>) => void) => {
      const before = selectedDraft?.configText
      const nextText = handleOpenCodeConfigPatch(mutator)
      if (nextText === null) {
        throw new Error(t("errors.openCodeConfigUnreadable"))
      }
      if (nextText === before) return
      await persistConfig("open_code", nextText)
      // The whole text is on disk now, model and all.
      const { model } = extractOpenCodeConfigValues(nextText)
      markDraftSaved("open_code", (saved) => ({
        ...saved,
        configText: nextText,
        model,
      }))
    },
    [handleOpenCodeConfigPatch, markDraftSaved, persistConfig, selectedDraft, t]
  )

  // A credential change as OpenCode reports it: the integrations it left, and
  // the running sessions that keep the old credentials until restarted.
  const applyOpenCodeCredentialChange = useCallback(
    (change: OpenCodeCredentialChange) => {
      setOpenCodeIntegrations(change.integrations)
      setOpenCodeIntegrationsError(null)
      reportAffectedSessions(change.stale_sessions)
    },
    [reportAffectedSessions]
  )

  // Connect (or edit) a provider from the dialog: a base URL override goes to
  // the config, the key to OpenCode's own credential store.
  const applyOpenCodeConnect = useCallback(
    async (request: OpenCodeConnectRequest) => {
      if (!selectedAgent || selectedAgent.agent_type !== "open_code") return
      const providerId = request.providerId
      setOpenCodeCredentialBusy(providerId)
      try {
        if (request.baseUrlOverride !== undefined) {
          await persistOpenCodeConfigNow((config) =>
            setWellKnownBaseUrl(config, providerId, request.baseUrlOverride)
          )
        }
        if (request.apiKey) {
          applyOpenCodeCredentialChange(
            await opencodeConnectKey({
              integrationId: providerId,
              key: request.apiKey,
              answer: request.answer ?? null,
              replace: request.replace,
            })
          )
        }
        toast.success(t("toasts.providerConnected", { providerId }))
      } catch (err) {
        toast.error(t("toasts.connectFailed", { providerId }), {
          description: toErrorMessage(err),
        })
        throw err
      } finally {
        setOpenCodeCredentialBusy(null)
      }
    },
    [applyOpenCodeCredentialChange, persistOpenCodeConfigNow, selectedAgent, t]
  )

  // Declare a custom provider, then connect its key. The block is saved
  // first: OpenCode only knows the integration once its config declares it.
  const applyOpenCodeCustomProvider = useCallback(
    async (input: CustomProviderInput & { apiKey: string }) => {
      if (!selectedAgent || selectedAgent.agent_type !== "open_code") return
      const providerId = input.id
      setOpenCodeCredentialBusy(providerId)
      try {
        await persistOpenCodeConfigNow((config) =>
          applyCustomProvider(config, input)
        )
        if (input.apiKey) {
          applyOpenCodeCredentialChange(
            await opencodeConnectKey({
              integrationId: providerId,
              key: input.apiKey,
              replace: true,
            })
          )
        }
        toast.success(t("toasts.providerConnected", { providerId }))
      } catch (err) {
        toast.error(t("toasts.connectFailed", { providerId }), {
          description: toErrorMessage(err),
        })
        throw err
      } finally {
        setOpenCodeCredentialBusy(null)
      }
    },
    [applyOpenCodeCredentialChange, persistOpenCodeConfigNow, selectedAgent, t]
  )

  // Disconnect a models.dev provider: its stored credentials go. A config
  // block it has (a base URL override) goes too, and once nothing connects it
  // any more, so do the model selections and rules naming it. One still
  // reachable through an environment variable keeps them.
  const handleOpenCodeDisconnect = useCallback(
    async (providerId: string, hasConfigBlock: boolean) => {
      if (!selectedAgent || selectedAgent.agent_type !== "open_code") return
      setOpenCodeCredentialBusy(providerId)
      try {
        const change = await opencodeDisconnectProvider(providerId)
        applyOpenCodeCredentialChange(change)
        const stillConnected = change.integrations.some(
          (i) => i.id === providerId && i.connections.length > 0
        )
        if (hasConfigBlock || !stillConnected) {
          await persistOpenCodeConfigNow((config) =>
            removeProviderFromConfig(config, providerId)
          )
        }
        toast.success(t("toasts.providerDisconnected", { providerId }))
      } catch (err) {
        toast.error(t("toasts.disconnectFailed", { providerId }), {
          description: toErrorMessage(err),
        })
      } finally {
        setOpenCodeCredentialBusy(null)
      }
    },
    [applyOpenCodeCredentialChange, persistOpenCodeConfigNow, selectedAgent, t]
  )

  const handleOpenCodeToggleEnabled = useCallback(
    async (providerId: string, enabled: boolean) => {
      try {
        await persistOpenCodeConfigNow((config) =>
          setProviderEnabled(config, providerId, enabled)
        )
      } catch (err) {
        toast.error(t("toasts.saveOpenCodeFailed"), {
          description: toErrorMessage(err),
        })
      }
    },
    [persistOpenCodeConfigNow, t]
  )

  // Re-read the models.dev catalog (bypassing the 24h cache) and OpenCode's
  // integrations, on demand.
  const handleOpenCodeRefreshCatalog = useCallback(async () => {
    setOpenCodeCatalogLoading(true)
    try {
      const list = await opencodeProviderCatalog(true)
      setOpenCodeCatalog(list)
      openCodeCatalogRequestedRef.current = true
      toast.success(t("toasts.catalogRefreshed", { count: list.length }))
    } catch (err) {
      console.error("[Settings] opencode catalog refresh failed:", err)
      toast.error(t("toasts.catalogRefreshFailed"), {
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setOpenCodeCatalogLoading(false)
    }
    if (selectedOpenCodeInstalled) void loadOpenCodeIntegrations()
  }, [loadOpenCodeIntegrations, selectedOpenCodeInstalled, t])

  // Forget a deleted custom provider's per-row editor state.
  const clearOpenCodeProviderUiState = useCallback((targetId: string) => {
    setOpenCodeProviderId((current) => (current === targetId ? "" : current))
    setOpenCodeNewModelIds((prev) => {
      if (typeof prev[targetId] === "undefined") return prev
      const next = { ...prev }
      delete next[targetId]
      return next
    })
    setOpenCodeModelConfigExpanded((prev) => {
      if (typeof prev[targetId] === "undefined") return prev
      const next = { ...prev }
      delete next[targetId]
      return next
    })
    setOpenCodeModelIdDrafts((prev) => {
      const prefix = `${targetId}:`
      const keys = Object.keys(prev).filter((key) => key.startsWith(prefix))
      if (keys.length === 0) return prev
      const next = { ...prev }
      for (const key of keys) {
        delete next[key]
      }
      return next
    })
  }, [])

  // Delete a custom provider: its stored credentials first (so a failure there
  // leaves the config as it was), then its block and everything naming it.
  const confirmOpenCodeProviderDelete = useCallback(async () => {
    const providerId = openCodeDeleteProviderId?.trim()
    if (!providerId) return
    setOpenCodeDeleteProviderId(null)
    if (!selectedAgent || selectedAgent.agent_type !== "open_code") return
    setOpenCodeCredentialBusy(providerId)
    try {
      if ((openCodeConnectedById.get(providerId)?.credentialCount ?? 0) > 0) {
        applyOpenCodeCredentialChange(
          await opencodeDisconnectProvider(providerId)
        )
      }
      await persistOpenCodeConfigNow((config) =>
        removeProviderFromConfig(config, providerId)
      )
      clearOpenCodeProviderUiState(providerId)
      toast.success(t("toasts.providerDeleted", { providerId }), {
        description: t("toasts.openCodeConfigSynced"),
      })
    } catch (err) {
      console.error("[Settings] remove opencode provider failed:", err)
      toast.error(t("toasts.providerDeleteFailed", { providerId }), {
        description: toErrorMessage(err),
      })
    } finally {
      setOpenCodeCredentialBusy(null)
    }
  }, [
    applyOpenCodeCredentialChange,
    clearOpenCodeProviderUiState,
    openCodeConnectedById,
    openCodeDeleteProviderId,
    persistOpenCodeConfigNow,
    selectedAgent,
    t,
  ])

  const handleOpenCodeProviderStatusChange = useCallback(
    (providerId: string, enabled: boolean) => {
      const targetId = providerId.trim()
      if (!targetId) return
      handleOpenCodeConfigPatch((config) =>
        setProviderEnabled(config, targetId, enabled)
      )
    },
    [handleOpenCodeConfigPatch]
  )

  const handleOpenCodeProviderFieldChange = useCallback(
    (providerId: string, key: "name" | "npm" | "baseURL", value: string) => {
      const targetId = providerId.trim()
      if (!targetId) return
      handleOpenCodeConfigPatch((config) => {
        const { block, shape } = providerBlockForEdit(config, targetId)
        if (key === "name") setProviderBlockName(block, value)
        else if (key === "npm") setProviderBlockNpm(block, shape, value)
        else setProviderBlockBaseUrl(block, shape, value)
      })
    },
    [handleOpenCodeConfigPatch]
  )

  const handleOpenCodeModelDraftChange = useCallback(
    (providerId: string, value: string) => {
      const targetId = providerId.trim()
      if (!targetId) return
      setOpenCodeNewModelIds((prev) => ({
        ...prev,
        [targetId]: value,
      }))
    },
    []
  )

  const handleOpenCodeAddModel = useCallback(
    (providerId: string) => {
      const targetProviderId = providerId.trim()
      if (!targetProviderId || !selectedOpenCodeConfig) return
      const nextModelId = (openCodeNewModelIds[targetProviderId] ?? "").trim()
      if (!nextModelId) return
      const targetProvider = selectedOpenCodeConfig.providers[targetProviderId]
      if (!targetProvider) return
      if (targetProvider.modelIds.includes(nextModelId)) {
        toast.error(t("errors.modelExists", { modelId: nextModelId }))
        return
      }
      handleOpenCodeConfigPatch((config) => {
        const { block } = providerBlockForEdit(config, targetProviderId)
        providerBlockModels(block)[nextModelId] = { name: nextModelId }
      })
      setOpenCodeNewModelIds((prev) => ({
        ...prev,
        [targetProviderId]: "",
      }))
    },
    [handleOpenCodeConfigPatch, openCodeNewModelIds, selectedOpenCodeConfig, t]
  )

  // The provider's models as picked from its own list: a model that stays
  // keeps its entry, a new one is `{name: id}`, an unpicked one goes.
  const handleOpenCodeSetModels = useCallback(
    (providerId: string, ids: string[]) => {
      const targetProviderId = providerId.trim()
      if (!targetProviderId) return
      handleOpenCodeConfigPatch((config) => {
        const { block } = providerBlockForEdit(config, targetProviderId)
        const previous = asObjectRecord(block.models) ?? {}
        const next: Record<string, unknown> = {}
        for (const id of ids) {
          next[id] = Object.prototype.hasOwnProperty.call(previous, id)
            ? previous[id]
            : { name: id }
        }
        block.models = next
      })
    },
    [handleOpenCodeConfigPatch]
  )

  const handleOpenCodeRemoveModel = useCallback(
    (providerId: string, modelId: string) => {
      const targetProviderId = providerId.trim()
      const targetModelId = modelId.trim()
      if (!targetProviderId || !targetModelId) return
      handleOpenCodeConfigPatch((config) => {
        if (!existingBlockModels(config, targetProviderId)) return
        const { block } = providerBlockForEdit(config, targetProviderId)
        const models = providerBlockModels(block)
        delete models[targetModelId]
        if (Object.keys(models).length === 0) delete block.models
      })
      const draftKey = `${targetProviderId}:${targetModelId}`
      setOpenCodeModelIdDrafts((prev) => {
        if (typeof prev[draftKey] === "undefined") return prev
        const next = { ...prev }
        delete next[draftKey]
        return next
      })
    },
    [handleOpenCodeConfigPatch]
  )

  const handleOpenCodeModelIdDraftChange = useCallback(
    (providerId: string, modelId: string, value: string) => {
      const targetProviderId = providerId.trim()
      const targetModelId = modelId.trim()
      if (!targetProviderId || !targetModelId) return
      const draftKey = `${targetProviderId}:${targetModelId}`
      setOpenCodeModelIdDrafts((prev) => ({
        ...prev,
        [draftKey]: value,
      }))
    },
    []
  )

  const handleOpenCodeModelIdCommit = useCallback(
    (providerId: string, modelId: string) => {
      const targetProviderId = providerId.trim()
      const targetModelId = modelId.trim()
      if (!targetProviderId || !targetModelId || !selectedOpenCodeConfig) return
      const draftKey = `${targetProviderId}:${targetModelId}`
      const rawDraft = openCodeModelIdDrafts[draftKey]
      if (typeof rawDraft !== "string") return
      const nextModelId = rawDraft.trim()

      if (!nextModelId || nextModelId === targetModelId) {
        setOpenCodeModelIdDrafts((prev) => {
          const next = { ...prev }
          delete next[draftKey]
          return next
        })
        return
      }

      if (!/^[A-Za-z0-9_.:-]+$/.test(nextModelId)) {
        toast.error(t("errors.modelIdPattern"))
        return
      }

      const targetProvider = selectedOpenCodeConfig.providers[targetProviderId]
      if (!targetProvider) return
      if (targetProvider.modelIds.includes(nextModelId)) {
        toast.error(t("errors.modelExists", { modelId: nextModelId }))
        return
      }

      handleOpenCodeConfigPatch((config) => {
        if (!existingBlockModels(config, targetProviderId)) return
        const { block } = providerBlockForEdit(config, targetProviderId)
        const models = providerBlockModels(block)
        const currentModel = asObjectRecord(models[targetModelId])
        if (!currentModel) return
        // `id` was the alias codeg's earlier releases wrote next to the key.
        delete currentModel.id
        models[nextModelId] = currentModel
        delete models[targetModelId]
      })

      setOpenCodeModelIdDrafts((prev) => {
        const next = { ...prev }
        delete next[draftKey]
        return next
      })
    },
    [
      handleOpenCodeConfigPatch,
      openCodeModelIdDrafts,
      selectedOpenCodeConfig,
      t,
    ]
  )

  const handleOpenCodeModelFieldChange = useCallback(
    (providerId: string, modelId: string, value: string) => {
      const targetProviderId = providerId.trim()
      const targetModelId = modelId.trim()
      if (!targetProviderId || !targetModelId) return
      handleOpenCodeConfigPatch((config) => {
        const { block } = providerBlockForEdit(config, targetProviderId)
        const models = providerBlockModels(block)
        const currentModel = asObjectRecord(models[targetModelId]) ?? {}
        models[targetModelId] = currentModel
        if (value.trim()) {
          currentModel.name = value
        } else {
          delete currentModel.name
        }
        // `id` was the alias codeg's earlier releases wrote next to the key.
        delete currentModel.id
      })
    },
    [handleOpenCodeConfigPatch]
  )

  const handleCodexConfigTomlTextChange = useCallback(
    (nextText: string) => {
      if (!selectedAgent || selectedAgent.agent_type !== "codex") return
      const important = extractCodexImportantValues(
        selectedDraft?.codexAuthJsonText ?? "",
        nextText
      )
      updateSelectedDraft((current) => ({
        ...current,
        codexConfigTomlText: nextText,
        apiBaseUrl: important.apiBaseUrl,
        apiKey: important.apiKey ?? current.apiKey,
        model: important.model,
        codexModelProvider: important.modelProvider,
        codexProviderOptions: important.providerOptions,
        codexSupportsWebsockets: important.supportsWebsockets,
        codexDefaultModeRequestUserInput: important.defaultModeRequestUserInput,
        codexSuppressUnstableFeaturesWarning:
          important.suppressUnstableFeaturesWarning,
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleCodexAuthModeChange = useCallback(
    (nextMode: CodexAuthMode) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "codex"
      )
        return

      if (nextMode === "chatgpt_subscription") {
        // Official subscription: set auth_mode to chatgpt, OPENAI_API_KEY to null
        const nextAuth = patchCodexAuthJsonText(
          selectedDraft.codexAuthJsonText,
          { authMode: "chatgpt" }
        )
        const nextAuthJsonText = nextAuth.authJsonText
        // Only `model_provider` goes. The save removes codeg's provider table
        // when it holds codeg's keys alone, and keeps one the user wrote into
        // whole (codex refuses a provider table missing its `name`).
        const nextConfigTomlText = updateTomlRootStringKey(
          selectedDraft.codexConfigTomlText,
          "model_provider",
          ""
        )
        const synced = extractCodexImportantValues(
          nextAuthJsonText,
          nextConfigTomlText
        )
        updateSelectedDraft((current) => {
          // A subscription runs on codex's own list: the provider source goes
          // with the provider, persisted by the save.
          const { catalog: _source, ...codexModelList } = current.codexModelList
          void _source
          return {
            ...current,
            codexModelList,
            codexAuthMode: nextMode,
            modelProviderId: null,
            codexAuthJsonText: nextAuthJsonText,
            codexConfigTomlText: nextConfigTomlText,
            envText: patchEnvText(current.envText, {
              OPENAI_API_KEY: "",
              OPENAI_BASE_URL: "",
            }),
            apiBaseUrl: "",
            apiKey: "",
            model: synced.model,
            codexModelProvider: synced.modelProvider,
            codexProviderOptions: synced.providerOptions,
            codexSupportsWebsockets: synced.supportsWebsockets,
            codexDefaultModeRequestUserInput:
              synced.defaultModeRequestUserInput,
            codexSuppressUnstableFeaturesWarning:
              synced.suppressUnstableFeaturesWarning,
          }
        })
        return
      }

      // "api_key" or "model_provider": ensure model_provider = "codeg" in toml
      const nextConfigTomlText = patchCodexConfigTomlText(
        selectedDraft.codexConfigTomlText,
        { modelProvider: CODEX_DEFAULT_MODEL_PROVIDER }
      )
      const nextAuthPatch = patchCodexAuthJsonText(
        selectedDraft.codexAuthJsonText,
        { authMode: null }
      )
      const nextAuthJsonText = nextAuthPatch.authJsonText
      const synced = extractCodexImportantValues(
        nextAuthJsonText,
        nextConfigTomlText
      )
      updateSelectedDraft((current) => ({
        ...current,
        codexAuthMode: nextMode,
        modelProviderId:
          nextMode === "model_provider" ? current.modelProviderId : null,
        codexAuthJsonText: nextAuthJsonText,
        codexConfigTomlText: nextConfigTomlText,
        apiBaseUrl: synced.apiBaseUrl,
        apiKey: synced.apiKey ?? current.apiKey,
        model: synced.model,
        codexModelProvider: CODEX_DEFAULT_MODEL_PROVIDER,
        codexProviderOptions: synced.providerOptions,
        codexSupportsWebsockets: synced.supportsWebsockets,
        codexDefaultModeRequestUserInput: synced.defaultModeRequestUserInput,
        codexSuppressUnstableFeaturesWarning:
          synced.suppressUnstableFeaturesWarning,
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleCodexModelListChange = useCallback(
    (next: CodexModelConfig) => {
      const defaultSlug = next.default ?? next.customs[0]?.slug ?? ""
      // `next` arrives already pruned of exclusions that no longer name a
      // listable official, so a plain count is the *effective* customization —
      // codeg only takes over codex's model table when something really deviates.
      const managed =
        next.customs.length > 0 ||
        (next.excludedOfficials?.length ?? 0) > 0 ||
        !!next.catalog
      updateSelectedDraft((current) => ({
        ...current,
        codexModelList: next,
        model: defaultSlug,
        // While codeg publishes a catalog, `model_catalog_json` and root
        // `model` are the backend's, written from this list on save, so the
        // text carries root `model` as it was loaded — a star placed before
        // the list became customized must not read as a hand edit. Otherwise
        // the star is root `model`.
        codexConfigTomlText: managed
          ? withRootModelOf(
              current.codexConfigTomlText,
              current.codexConfigTomlBaseline
            )
          : updateTomlRootStringKey(
              current.codexConfigTomlText,
              "model",
              defaultSlug
            ),
      }))
    },
    [updateSelectedDraft]
  )

  // Where the Codex model editor takes a provider's own list from: the bound
  // provider (its key, read-only), or the panel's API URL and key.
  const codexCatalogEndpoint = useMemo<CodexCatalogEndpoint | null>(() => {
    if (!selectedDraft || selectedAgent?.agent_type !== "codex") return null
    if (selectedDraft.codexAuthMode === "model_provider") {
      const provider = modelProviders.find(
        (p) => p.id === selectedDraft.modelProviderId
      )
      if (!provider) return null
      return {
        baseUrl: endpointUrl(provider, "openai_responses") ?? "",
        keySource: { kind: "provider", providerId: provider.id },
        showStatus: true,
      }
    }
    if (selectedDraft.codexAuthMode === "api_key") {
      const apiKey = selectedDraft.apiKey.trim()
      return {
        baseUrl: selectedDraft.apiBaseUrl,
        keySource: apiKey ? { kind: "inline", apiKey } : null,
        showStatus: true,
      }
    }
    return null
  }, [selectedAgent?.agent_type, selectedDraft, modelProviders])

  const handleCodexImportantConfigChange = useCallback(
    (key: "apiBaseUrl" | "apiKey" | "model", value: string) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "codex"
      )
        return
      const nextAuth =
        key === "apiKey"
          ? patchCodexAuthJsonText(selectedDraft.codexAuthJsonText, {
              apiKey: value,
            })
          : {
              authJsonText: selectedDraft.codexAuthJsonText,
              recoveredFromInvalid: false,
            }
      const nextToml =
        key === "apiBaseUrl"
          ? patchCodexConfigTomlText(selectedDraft.codexConfigTomlText, {
              apiBaseUrl: value,
              modelProvider: selectedDraft.codexModelProvider,
            })
          : key === "model"
            ? patchCodexConfigTomlText(selectedDraft.codexConfigTomlText, {
                model: value,
              })
            : selectedDraft.codexConfigTomlText
      if (nextAuth.recoveredFromInvalid) {
        toast.warning(t("warnings.authRecoveredStructured"))
      }
      const synced = extractCodexImportantValues(
        nextAuth.authJsonText,
        nextToml
      )
      updateSelectedDraft((current) => ({
        ...applyImportantFieldToDraft(current, key, value),
        apiBaseUrl: synced.apiBaseUrl,
        apiKey: synced.apiKey ?? current.apiKey,
        model: synced.model,
        codexModelProvider: synced.modelProvider,
        codexProviderOptions: synced.providerOptions,
        codexSupportsWebsockets: synced.supportsWebsockets,
        codexDefaultModeRequestUserInput: synced.defaultModeRequestUserInput,
        codexSuppressUnstableFeaturesWarning:
          synced.suppressUnstableFeaturesWarning,
        codexAuthJsonText: nextAuth.authJsonText,
        codexConfigTomlText: nextToml,
      }))
    },
    [selectedAgent, selectedDraft, t, updateSelectedDraft]
  )

  const handleCodexSupportsWebsocketsChange = useCallback(
    (enabled: boolean) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "codex" ||
        // The switch is not rendered then; the guard keeps any other caller
        // from pinning a subscription onto an empty codeg provider.
        !codexWebsocketSwitchApplies(
          selectedDraft.codexAuthMode,
          selectedDraft.codexModelProvider
        )
      )
        return
      const nextToml = patchCodexConfigTomlText(
        selectedDraft.codexConfigTomlText,
        {
          modelProvider: selectedDraft.codexModelProvider,
          supportsWebsockets: enabled,
        }
      )
      const synced = extractCodexImportantValues(
        selectedDraft.codexAuthJsonText,
        nextToml
      )
      updateSelectedDraft((current) => ({
        ...current,
        apiBaseUrl: synced.apiBaseUrl,
        apiKey: synced.apiKey ?? current.apiKey,
        model: synced.model,
        codexModelProvider: synced.modelProvider,
        codexProviderOptions: synced.providerOptions,
        codexSupportsWebsockets: synced.supportsWebsockets,
        codexDefaultModeRequestUserInput: synced.defaultModeRequestUserInput,
        codexSuppressUnstableFeaturesWarning:
          synced.suppressUnstableFeaturesWarning,
        codexConfigTomlText: nextToml,
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleCodexDefaultModeRequestUserInputChange = useCallback(
    (enabled: boolean) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "codex"
      )
        return
      const nextToml = patchCodexConfigTomlText(
        selectedDraft.codexConfigTomlText,
        { defaultModeRequestUserInput: enabled }
      )
      const synced = extractCodexImportantValues(
        selectedDraft.codexAuthJsonText,
        nextToml
      )
      updateSelectedDraft((current) => ({
        ...current,
        apiBaseUrl: synced.apiBaseUrl,
        apiKey: synced.apiKey ?? current.apiKey,
        model: synced.model,
        codexModelProvider: synced.modelProvider,
        codexProviderOptions: synced.providerOptions,
        codexSupportsWebsockets: synced.supportsWebsockets,
        codexDefaultModeRequestUserInput: synced.defaultModeRequestUserInput,
        codexSuppressUnstableFeaturesWarning:
          synced.suppressUnstableFeaturesWarning,
        codexConfigTomlText: nextToml,
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleCodexSuppressUnstableFeaturesWarningChange = useCallback(
    (enabled: boolean) => {
      if (
        !selectedAgent ||
        !selectedDraft ||
        selectedAgent.agent_type !== "codex"
      )
        return
      const nextToml = patchCodexSuppressUnstableFeaturesWarning(
        selectedDraft.codexConfigTomlText,
        enabled
      )
      const synced = extractCodexImportantValues(
        selectedDraft.codexAuthJsonText,
        nextToml
      )
      updateSelectedDraft((current) => ({
        ...current,
        apiBaseUrl: synced.apiBaseUrl,
        apiKey: synced.apiKey ?? current.apiKey,
        model: synced.model,
        codexModelProvider: synced.modelProvider,
        codexProviderOptions: synced.providerOptions,
        codexSupportsWebsockets: synced.supportsWebsockets,
        codexDefaultModeRequestUserInput: synced.defaultModeRequestUserInput,
        codexSuppressUnstableFeaturesWarning:
          synced.suppressUnstableFeaturesWarning,
        codexConfigTomlText: nextToml,
      }))
    },
    [selectedAgent, selectedDraft, updateSelectedDraft]
  )

  const handleCodexDeviceLogin = useCallback(async () => {
    setCodexLoginStatus("requesting")
    setCodexLoginError(null)
    setCodexDeviceCode(null)
    codexPollCancelledRef.current = false
    try {
      const resp = await codexRequestDeviceCode()
      setCodexDeviceCode(resp)
      setCodexLoginStatus("polling")
    } catch (err) {
      const msg = toErrorMessage(err)
      setCodexLoginError(msg)
      setCodexLoginStatus("error")
    }
  }, [])

  const cancelCodexDeviceLogin = useCallback(() => {
    codexPollCancelledRef.current = true
    setCodexLoginStatus("idle")
    setCodexDeviceCode(null)
    setCodexLoginError(null)
  }, [])

  useEffect(() => {
    if (codexLoginStatus !== "polling" || !codexDeviceCode) return
    codexPollCancelledRef.current = false
    const pollInterval = (codexDeviceCode.interval || 5) * 1000
    const deadline = Date.now() + 15 * 60 * 1000
    let timer: ReturnType<typeof setTimeout> | null = null
    let active = true

    const poll = async () => {
      if (!active || codexPollCancelledRef.current) return
      if (Date.now() > deadline) {
        setCodexLoginError(t("codex.loginTimeout"))
        setCodexLoginStatus("error")
        setCodexDeviceCode(null)
        return
      }
      try {
        const result = await codexPollDeviceCode({
          deviceAuthId: codexDeviceCode.deviceAuthId,
          userCode: codexDeviceCode.userCode,
        })
        if (!active || codexPollCancelledRef.current) return
        if (result.status === "success") {
          setCodexLoginStatus("success")
          setCodexDeviceCode(null)
          const authJson = JSON.stringify(
            {
              auth_mode: "chatgpt",
              OPENAI_API_KEY: null,
              tokens: {
                id_token: result.idToken,
                access_token: result.accessToken,
                refresh_token: result.refreshToken,
                account_id: result.accountId ?? "",
              },
              last_refresh: new Date().toISOString(),
            },
            null,
            2
          )
          updateSelectedDraft((current) => ({
            ...current,
            codexAuthJsonText: authJson,
          }))
          const draft = drafts.codex
          if (draft) {
            const codexEnvText =
              draft.codexAuthMode === "chatgpt_subscription"
                ? patchEnvText(draft.envText, {
                    OPENAI_API_KEY: "",
                    OPENAI_BASE_URL: "",
                  })
                : draft.envText
            try {
              // Persist sequentially, never in parallel: persistEnv
              // (acp_update_agent_env) rewrites ~/.codex/config.toml to sync the
              // root `model`, while persistConfig writes the full config.toml
              // (including base_url). Running both at once races two
              // read-modify-write cycles on the same file, letting the model
              // sync clobber the just-written base_url. persistConfig runs last
              // so its authoritative config.toml wins.
              await persistEnv(
                "codex",
                draft.enabled,
                codexEnvText,
                providerBindingOf("codex", draft)
              )
              await persistConfig("codex", draft.configText, {
                codexAuthJsonText: authJson,
                codexConfigTomlText: draft.codexConfigTomlText,
                codexConfigTomlBaseline: draft.codexConfigTomlBaseline,
                codexModelCatalog:
                  serializeCodexModelConfig(draft.codexModelList) ?? "",
                codexSandbox: codexSandboxSaveConfig(draft),
              })
              // Everything the draft held is stored with the new login.
              markDraftSaved("codex", () => ({
                ...draft,
                codexAuthJsonText: authJson,
              }))
            } catch (err) {
              toast.error(t("codex.loginSaveFailed"), {
                description: describeCodexSaveError(err, tCatalog),
              })
            }
          }
          return
        }
        if (result.status === "error") {
          setCodexLoginError(result.message ?? "Unknown error")
          setCodexLoginStatus("error")
          setCodexDeviceCode(null)
          return
        }
        timer = setTimeout(poll, pollInterval)
      } catch {
        if (!active || codexPollCancelledRef.current) return
        timer = setTimeout(poll, pollInterval)
      }
    }

    timer = setTimeout(poll, pollInterval)
    return () => {
      active = false
      if (timer) clearTimeout(timer)
    }
  }, [
    codexLoginStatus,
    codexDeviceCode,
    drafts.codex,
    markDraftSaved,
    persistConfig,
    persistEnv,
    updateSelectedDraft,
    t,
    tCatalog,
  ])

  useEffect(() => {
    if (selectedAgent?.agent_type !== "codex" && codexLoginStatus !== "idle") {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- stops the external device-login polling when leaving Codex
      cancelCodexDeviceLogin()
    }
  }, [selectedAgent, codexLoginStatus, cancelCodexDeviceLogin])

  const readinessOf = (agentType: AgentType) =>
    readiness.snapshots.find(
      (snapshot) => snapshot.instance === formatAgentInstanceId(agentType)
    ) ?? null

  // The enable switch acts at once and on its own: it stores the saved copy's
  // env and binding (never the draft's unsaved edits) with the new state, and
  // moves the draft and its saved copy together, so it neither saves nor drops
  // an edit. The saved copy holds what a panel's own save folded in, too.
  const setAgentEnabled = async (agent: AcpAgentInfo, enabled: boolean) => {
    const agentType = agent.agent_type
    const stored =
      draftState.saved[agentType] ??
      draftState.drafts[agentType] ??
      buildAgentDraft(agent)
    setDraftState((state) => {
      const draft = state.drafts[agentType] ?? buildAgentDraft(agent)
      const saved = state.saved[agentType] ?? draft
      return {
        drafts: { ...state.drafts, [agentType]: { ...draft, enabled } },
        saved: { ...state.saved, [agentType]: { ...saved, enabled } },
      }
    })
    try {
      await persistEnv(
        agentType,
        enabled,
        stored.envText,
        providerBindingOf(agentType, stored)
      )
    } catch (err) {
      console.error("[Settings] persist enabled failed:", err)
      toast.error(t("toasts.saveAgentSwitchFailed"), {
        description: toErrorMessage(err),
      })
    }
  }

  // The overview's checks describe the same install as a fix just applied
  // to the shown agent: run them again.
  const recheckAfterFix = (kind: AgentType) => {
    if (kind !== selectedAgentType) return
    runPreflight(kind, true).catch((err) => {
      console.error("[Settings] preflight after fix failed:", err)
    })
  }

  // Installing and choosing a binary explain themselves first, each in a
  // dialog of its own (DESIGN §8.4); what their requests return lands on the
  // rows at once.
  const fixDialogs = useAgentFixDialogs({
    onSnapshot: (snapshot) => {
      receiveReadiness(snapshot)
      if (snapshot.install.type !== "installing") {
        recheckAfterFix(instanceKind(snapshot.instance))
      }
    },
  })

  // An install's end arrives later, as a readiness event, whether its dialog
  // is still open or not: when the shown agent's install stops running, its
  // checks run again.
  const selectedInstall = selectedAgentType
    ? (readinessOf(selectedAgentType)?.install.type ?? null)
    : null
  const lastInstallRef = useRef<{
    agentType: AgentType | null
    install: string | null
  }>({ agentType: null, install: null })
  useEffect(() => {
    const last = lastInstallRef.current
    lastInstallRef.current = {
      agentType: selectedAgentType,
      install: selectedInstall,
    }
    if (!selectedAgentType || last.agentType !== selectedAgentType) return
    if (last.install !== "installing") return
    if (selectedInstall !== "idle" && selectedInstall !== "failed") return
    // eslint-disable-next-line react-hooks/set-state-in-effect -- the checks query the backend again once the install has ended
    runPreflight(selectedAgentType, true).catch((err) => {
      console.error("[Settings] preflight after install failed:", err)
    })
  }, [runPreflight, selectedAgentType, selectedInstall])

  // A readiness row's one fix. Installing and choosing a binary open their
  // dialogs; signing in opens the sign-in dialog; "Update mine" (the user's
  // own install: Codeg only shows its update command, and can run it in a
  // terminal) opens the diagnostics; enabling takes the enable switch's own
  // path so the page's draft follows; the backend carries out the rest.
  const handleReadinessFix = (instance: AgentInstanceId, fix: ReadinessFix) => {
    const kind = instanceKind(instance)
    const agent = agents.find((a) => a.agent_type === kind) ?? null
    if (fixDialogs.handle(instance, fix)) return
    switch (fix) {
      case "unknown":
        return
      case "sign_in":
        setSignInInstance(instance)
        return
      case "update_mine":
        setDiagnosticsTarget({ agentType: kind, instance })
        return
      case "enable":
        if (agent && instance === formatAgentInstanceId(kind)) {
          void setAgentEnabled(agent, true).then(() =>
            refreshReadiness(instance)
          )
          return
        }
        break
    }
    void applyReadiness(instance, fix).then(() => recheckAfterFix(kind))
  }

  const fixAgentRow = (agentType: AgentType) => {
    const snapshot = readinessOf(agentType)
    if (snapshot?.fix) handleReadinessFix(snapshot.instance, snapshot.fix)
  }

  const selectedDirty = selectedAgent
    ? agentDirty(selectedAgent.agent_type)
    : false
  const selectedSaveBusy =
    pageSaving !== null ||
    selectedIsSaving ||
    selectedIsSavingInstructions ||
    selectedGrokSaving

  // Leaving an agent with unsaved changes asks first: save them, discard
  // them, or stay.
  const requestSelectAgent = (agentType: AgentType) => {
    if (
      selectedAgentType &&
      agentType !== selectedAgentType &&
      agentDirty(selectedAgentType)
    ) {
      setLeaveTarget({ next: agentType })
      return
    }
    selectAgent(agentType)
  }

  // Closing the window (or reloading it) with unsaved changes asks too.
  const anyDirty = agents.some((agent) => agentDirty(agent.agent_type))
  useEffect(() => {
    if (!anyDirty) return
    const warn = (event: BeforeUnloadEvent) => {
      event.preventDefault()
    }
    window.addEventListener("beforeunload", warn)
    return () => window.removeEventListener("beforeunload", warn)
  }, [anyDirty])

  // Stores what the agent's settings hold, the way its own panel's Save
  // did: the same calls, in the same order. `true` when all of it is stored.
  const saveAgentSettings = async (
    agent: AcpAgentInfo,
    draft: AgentDraft
  ): Promise<boolean> => {
    const agentType = agent.agent_type
    const saved = draftState.saved[agentType]
    const binding = providerBindingOf(agentType, draft)
    const saveEnv = (envText = draft.envText) =>
      persistEnv(agentType, draft.enabled, envText, binding)
    // The env editor (or the binding) moved: agents whose settings save
    // doesn't carry the env store it on its own.
    const envChanged =
      !saved ||
      draft.envText !== saved.envText ||
      draft.modelProviderId !== saved.modelProviderId ||
      draft.modelProviderProtocol !== saved.modelProviderProtocol
    const savedHint = { description: t("toasts.configSavedHint") }

    switch (agentType) {
      case "codex": {
        const codexEnvText =
          draft.codexAuthMode === "chatgpt_subscription"
            ? patchEnvText(draft.envText, {
                OPENAI_API_KEY: "",
                OPENAI_BASE_URL: "",
              })
            : draft.envText
        try {
          // Sequentially, never in parallel: persistEnv
          // (acp_update_agent_env) rewrites ~/.codex/config.toml to sync the
          // root `model`, while persistConfig writes the full config.toml
          // including base_url. Running both at once races two
          // read-modify-write cycles on the same file, letting the model sync
          // clobber the just-written base_url (the API key in auth.json is
          // unaffected, so the key saves but the URL silently does not).
          // persistConfig runs last so its authoritative config.toml wins.
          await saveEnv(codexEnvText)
          await persistConfig(agentType, draft.configText, {
            codexAuthJsonText: draft.codexAuthJsonText,
            codexConfigTomlText: draft.codexConfigTomlText,
            codexConfigTomlBaseline: draft.codexConfigTomlBaseline,
            codexModelCatalog:
              serializeCodexModelConfig(draft.codexModelList) ?? "",
            codexSandbox: codexSandboxSaveConfig(draft),
          })
        } catch (err) {
          console.error("[Settings] save codex native config failed:", err)
          toast.error(t("toasts.saveCodexNativeFailed"), {
            description: describeCodexSaveError(err, tCatalog),
          })
          return false
        }
        markDraftSaved(agentType, () => draft)
        // The backend wrote the keys it manages (catalog,
        // `model_catalog_json`, root `model`); start the next edit from what
        // is on disk.
        await reseedAgentDraft("codex", draft)
        toast.success(t("toasts.codexSaved"), savedHint)
        return true
      }
      case "gemini":
      case "open_claw":
        try {
          await Promise.all([
            saveEnv(),
            persistConfig(agentType, draft.configText),
          ])
        } catch (err) {
          console.error(`[Settings] save ${agentType} config failed:`, err)
          toast.error(
            agentType === "gemini"
              ? t("toasts.saveGeminiFailed")
              : t("toasts.saveOpenClawFailed"),
            { description: toErrorMessage(err) }
          )
          return false
        }
        markDraftSaved(agentType, () => draft)
        toast.success(
          agentType === "gemini"
            ? t("toasts.geminiSaved")
            : t("toasts.openClawSaved"),
          savedHint
        )
        return true
      case "open_code":
      case "cline":
        try {
          if (envChanged) await saveEnv()
          await persistConfig(agentType, draft.configText)
        } catch (err) {
          console.error(`[Settings] save ${agentType} config failed:`, err)
          toast.error(
            agentType === "open_code"
              ? t("toasts.saveOpenCodeFailed")
              : t("toasts.saveClineFailed"),
            { description: toErrorMessage(err) }
          )
          return false
        }
        markDraftSaved(agentType, () => draft)
        toast.success(
          agentType === "open_code"
            ? t("toasts.openCodeSaved")
            : t("toasts.clineSaved"),
          savedHint
        )
        return true
      case "hermes": {
        // The raw config.yaml when it was edited, else the structured fields
        // (saved only for a provider Codeg knows).
        const mode =
          saved && draft.hermesConfigYaml !== saved.hermesConfigYaml
            ? "raw"
            : selectedHermesProviderOption
              ? "structured"
              : null
        if (envChanged) {
          try {
            await saveEnv()
          } catch (err) {
            console.error("[Settings] save env failed:", err)
            toast.error(t("toasts.saveEnvFailed"), {
              description: toErrorMessage(err),
            })
            return false
          }
          markDraftSaved(agentType, (prev) => ({
            ...prev,
            envText: draft.envText,
            modelProviderId: draft.modelProviderId,
            modelProviderProtocol: draft.modelProviderProtocol,
          }))
        }
        if (mode) return handleSaveHermesConfig(mode)
        if (envChanged) toast.success(t("toasts.configSaved"), savedHint)
        return true
      }
      case "grok":
        setGrokSaving(true)
        try {
          // Config first, so a malformed raw edit fails before the API key is
          // touched. buildGrokSaveOptions sends the raw text only when the
          // user actually edited it (else the merge runs against fresh
          // on-disk config).
          const grokSave = buildGrokSaveOptions(draft, agent.grok_config_toml)
          await persistConfig(agentType, draft.configText, grokSave)
          // The levels just written are what the chips now start from, even
          // if the re-read below fails: moving them back to the old baseline
          // would otherwise send null and leave this list on disk.
          const writtenLevels = grokSave.grokStructured.customReasoningEfforts
          if (writtenLevels) {
            updateSelectedDraft((current) => ({
              ...current,
              grokCustomReasoningEffortsBaseline: writtenLevels,
            }))
          }
          const writtenExtras = grokSave.grokStructured.customExtraModels
          if (writtenExtras) {
            updateSelectedDraft((current) => ({
              ...current,
              grokCustomExtraModelsBaseline: writtenExtras,
            }))
          }
          // Independent second write (the API key lives in env). If it fails
          // after config committed, report that partial outcome honestly
          // rather than a blanket fail.
          try {
            await saveEnv()
          } catch (envErr) {
            console.error("[Settings] save grok api key failed:", envErr)
            await reseedGrokDraft()
            toast.error(t("toasts.saveGrokApiKeyFailed"), {
              description: toErrorMessage(envErr),
            })
            return false
          }
          markDraftSaved(agentType, () => draft)
          await reseedGrokDraft()
          toast.success(t("toasts.grokSaved"), savedHint)
          return true
        } catch (err) {
          console.error("[Settings] save grok settings failed:", err)
          toast.error(t("toasts.saveGrokNativeFailed"), {
            description: toErrorMessage(err),
          })
          return false
        } finally {
          setGrokSaving(false)
        }
    }

    if (!usesGenericEditor(agentType)) {
      // An agent whose own panels save its settings: the page stores the env
      // editor and the binding.
      try {
        await saveEnv()
      } catch (err) {
        console.error("[Settings] save env failed:", err)
        toast.error(t("toasts.saveEnvFailed"), {
          description: toErrorMessage(err),
        })
        return false
      }
      markDraftSaved(agentType, () => draft)
      toast.success(t("toasts.configSaved"), savedHint)
      return true
    }

    // When a Claude provider is bound, the on-disk config loaded into
    // configText may carry stale model keys (e.g. a leftover custom model
    // option) from before the binding — re-derive them from the provider so
    // persistConfig cannot write a stale value back over the backend bind
    // cascade (invalid JSON passes through so persistConfig still surfaces
    // the error). Sequence env→config (never parallel): persistEnv also
    // rewrites config.env on the backend, so concurrent writes would
    // interleave two writers of ~/.claude/settings.json.
    let configToSave = configTextForClaudeSave(
      draft.configText,
      agentType,
      draft.modelProviderId,
      boundProviderView(
        agentType,
        modelProviders.find((p) => p.id === draft.modelProviderId),
        draft.modelProviderProtocol,
        bindingModelOf(agentType, draft)
      )
    )
    // Materialize the Claude hardening toggles so the shown default positions
    // are actually applied on save — writing the explicit "1"/"0" into both
    // the native config `env` and the DB env overlay — regardless of whether
    // the user touched the switches. Invalid JSON is left untouched so
    // persistConfig surfaces the error.
    let envToSave = draft.envText
    if (agentType === "claude_code") {
      const materialized = materializeClaudeHardeningFlags(
        configToSave,
        envToSave,
        {
          sendAttributionHeader: draft.claudeSendAttributionHeader,
          disableNonessentialTraffic: draft.claudeDisableNonessentialTraffic,
        }
      )
      configToSave = materialized.configText
      envToSave = materialized.envText
    }
    // The extra /model rows of an unbound Claude are kept by codeg, not in a
    // config file (a bound provider keeps its own): stored once they moved.
    const pickerToSave =
      agentType === "claude_code" &&
      draft.modelProviderId == null &&
      !sameModelIds(draft.claudePickerModels, draft.claudePickerModelsBaseline)
        ? draft.claudePickerModels
        : null
    try {
      await saveEnv(envToSave)
      await persistConfig(agentType, configToSave, {
        // Only an edited text: an untouched one would write a stale copy
        // over the file (or create an empty one).
        systemInstructionsText:
          agent.system_instructions_file_path &&
          draft.systemInstructionsText !== draft.systemInstructionsBaseline
            ? draft.systemInstructionsText
            : undefined,
        systemInstructionsFilePath:
          agent.system_instructions_file_path ?? undefined,
      })
      // Stored — but for the extra /model rows, written next.
      markDraftSaved(agentType, (prev) => ({
        ...draft,
        claudePickerModels: pickerToSave
          ? prev.claudePickerModels
          : draft.claudePickerModels,
      }))
      if (pickerToSave) {
        await acpUpdateClaudeModelPicker(pickerToSave)
        updateDraftAndSaved(agentType, (current) => ({
          ...current,
          claudePickerModelsBaseline: pickerToSave,
        }))
        markDraftSaved(agentType, (prev) => ({
          ...prev,
          claudePickerModels: pickerToSave,
        }))
      }
      // Reflect the provider-authoritative rewrite AND the materialized
      // hardening flags in the editors so the textareas don't show stale
      // values until reload — and so a later env-only save doesn't persist a
      // stale envText that drops the flags from the DB overlay. Each inner
      // guard preserves an edit the user typed while the save was in flight.
      const syncedConfig =
        configToSave !== draft.configText
          ? normalizeConfigText(configToSave)
          : null
      const syncEnv = envToSave !== draft.envText
      if (syncedConfig !== null || syncEnv) {
        updateDraftAndSaved(agentType, (current) => {
          let next = current
          if (
            syncedConfig !== null &&
            current.configText === draft.configText
          ) {
            next = { ...next, configText: syncedConfig }
          }
          if (syncEnv && current.envText === draft.envText) {
            next = { ...next, envText: envToSave }
          }
          return next
        })
      }
      toast.success(t("toasts.configSaved"), savedHint)
      return true
    } catch (err) {
      console.error("[Settings] save config management failed:", err)
      toast.error(t("toasts.saveConfigManagementFailed"), {
        description: toErrorMessage(err),
      })
      return false
    }
  }

  // The page's one Save: everything the shown agent's draft holds, its
  // instructions file included. `true` when all of it was stored.
  const saveSelected = async (): Promise<boolean> => {
    if (!selectedAgent || !selectedDraft) return false
    if (selectedMissingModelProvider) {
      toast.error(t("toasts.modelProviderRequired"))
      return false
    }
    const agent = selectedAgent
    const draft = selectedDraft
    const instructionsFile = agent.system_instructions_file_path
    const instructionsChanged =
      Boolean(instructionsFile) &&
      draft.systemInstructionsText !== draft.systemInstructionsBaseline
    setPageSaving(agent.agent_type)
    try {
      if (!(await saveAgentSettings(agent, draft))) return false
      // The generic editor's config save carried them already.
      if (instructionsChanged && !usesGenericEditor(agent.agent_type)) {
        return await persistSystemInstructions(
          agent.agent_type,
          draft.systemInstructionsText,
          instructionsFile
        )
      }
      return true
    } finally {
      setPageSaving(null)
    }
  }

  const leaveAgent = async (save: boolean) => {
    const target = leaveTarget
    if (!target || !selectedAgent) return
    if (save) {
      if (!(await saveSelected())) return
    } else {
      discardAgentDraft(selectedAgent.agent_type)
    }
    setLeaveTarget(null)
    selectAgent(target.next)
  }

  const readinessLabels = {
    status: (status: AgentListStatus) => t(LIST_STATUS_KEY[status]),
    fix: (fix: ReadinessFix) =>
      fix === "unknown" ? null : tReadiness(READINESS_FIX_KEY[fix]),
  }

  const agentListItems = sortedAgents.map((agent) => {
    const instance = formatAgentInstanceId(agent.agent_type)
    return agentListItem({
      agent,
      snapshot: readinessOf(agent.agent_type),
      loaded: readiness.loaded,
      // Detected again, or its checks (the overview's) running.
      checking: Boolean(
        readiness.refreshing[instance] || checking[agent.agent_type]
      ),
      enabled: (drafts[agent.agent_type] ?? buildAgentDraft(agent)).enabled,
      dirty: agentDirty(agent.agent_type),
      fixBusy: Boolean(readiness.busy[instance]),
      labels: readinessLabels,
    })
  })

  const dialogs = (
    <>
      <AddCustomAgentDialog
        open={addCustomOpen}
        onOpenChange={setAddCustomOpen}
        onAdded={() => void refreshAgents()}
      />

      {/* Keyed by the id so switching agents never leaks a previous form. */}
      {editCustomAgentId !== null && (
        <AddCustomAgentDialog
          key={editCustomAgentId}
          open
          editRegistryId={editCustomAgentId}
          onOpenChange={(next) => {
            if (!next) setEditCustomAgentId(null)
          }}
          onAdded={() => void refreshAgents()}
        />
      )}

      <AlertDialog
        open={Boolean(openCodeDeleteProviderId)}
        onOpenChange={(open) => {
          if (!open) setOpenCodeDeleteProviderId(null)
        }}
      >
        <AlertDialogContent size="sm">
          <AlertDialogHeader>
            <AlertDialogTitle>
              {t("dialogs.confirmDeleteProvider", {
                providerId: openCodeDeleteProviderId ?? "",
              })}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {t("dialogs.confirmDeleteProviderDescription")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={selectedIsSaving}>
              {t("actions.cancel")}
            </AlertDialogCancel>
            <Button
              variant="destructive"
              onClick={confirmOpenCodeProviderDelete}
              disabled={selectedIsSaving}
            >
              {selectedIsSaving ? (
                <>
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  {t("actions.deleting")}
                </>
              ) : (
                <>
                  <Trash2 className="h-3.5 w-3.5" />
                  {t("actions.confirmDelete")}
                </>
              )}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog
        open={Boolean(uninstallConfirmAgent)}
        onOpenChange={(open) => {
          if (!open) setUninstallConfirmAgent(null)
        }}
      >
        <AlertDialogContent size="sm">
          <AlertDialogHeader>
            <AlertDialogTitle>
              {t("dialogs.confirmUninstall", {
                name: uninstallConfirmAgent?.name ?? "Agent",
              })}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {t("dialogs.confirmUninstallDescription")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel
              disabled={
                uninstallConfirmAgent
                  ? Boolean(busyBinaryAction[uninstallConfirmAgent.agent_type])
                  : false
              }
            >
              {t("actions.cancel")}
            </AlertDialogCancel>
            <Button
              variant="destructive"
              onClick={confirmUninstall}
              disabled={
                uninstallConfirmAgent
                  ? Boolean(busyBinaryAction[uninstallConfirmAgent.agent_type])
                  : false
              }
            >
              {uninstallConfirmAgent &&
              busyBinaryAction[uninstallConfirmAgent.agent_type] ? (
                <>
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  {t("actions.uninstalling")}
                </>
              ) : (
                <>
                  <Trash2 className="h-3.5 w-3.5" />
                  {t("actions.confirmUninstall")}
                </>
              )}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog
        open={Boolean(removeConfirmAgent)}
        onOpenChange={(open) => {
          if (!open) setRemoveConfirmAgent(null)
        }}
      >
        <AlertDialogContent size="sm">
          <AlertDialogHeader>
            <AlertDialogTitle>{t("customAgentRemove")}</AlertDialogTitle>
            <AlertDialogDescription>
              {t("customAgentRemoveConfirm", {
                name: removeConfirmAgent?.name ?? "Agent",
              })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={removingCustomAgent}>
              {t("actions.cancel")}
            </AlertDialogCancel>
            <Button
              variant="destructive"
              onClick={confirmRemoveCustomAgent}
              disabled={removingCustomAgent}
            >
              {removingCustomAgent ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Trash2 className="h-3.5 w-3.5" />
              )}
              {t("customAgentRemove")}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog
        open={Boolean(customInstallAgent)}
        onOpenChange={(open) => {
          if (!open) setCustomInstallAgent(null)
        }}
      >
        <AlertDialogContent size="sm">
          <AlertDialogHeader>
            <AlertDialogTitle>
              {t("dialogs.customInstallTitle", {
                name: customInstallAgent?.name ?? "Agent",
              })}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {t("dialogs.customInstallDescription")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <div className="space-y-1.5">
            <label
              htmlFor="custom-version-input"
              className="text-xs font-medium"
            >
              {t("dialogs.customInstallVersionLabel")}
            </label>
            <Input
              id="custom-version-input"
              autoFocus
              value={customVersionInput}
              placeholder={customInstallAgent?.registry_version ?? "1.0.0"}
              onChange={(e) => setCustomVersionInput(e.target.value)}
              {...ime.props}
              onKeyDown={(e) => {
                if (ime.isComposing(e)) return
                if (
                  e.key === "Enter" &&
                  isValidCustomVersion(customVersionInput)
                ) {
                  e.preventDefault()
                  confirmCustomInstall()
                }
              }}
            />
            {customVersionInput.trim() !== "" &&
              !isValidCustomVersion(customVersionInput) && (
                <p className="text-2xs text-red-500">
                  {t("dialogs.customInstallInvalid")}
                </p>
              )}
          </div>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("actions.cancel")}</AlertDialogCancel>
            <Button
              onClick={confirmCustomInstall}
              disabled={!isValidCustomVersion(customVersionInput)}
            >
              <PackagePlus className="h-3.5 w-3.5" />
              {t("dialogs.customInstallSubmit")}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog
        open={Boolean(upgradeLatestTarget)}
        onOpenChange={(open) => {
          if (!open) setUpgradeLatestTarget(null)
        }}
      >
        <AlertDialogContent size="sm">
          <AlertDialogHeader>
            <AlertDialogTitle>
              {t("dialogs.confirmUpgradeToLatest", {
                name: upgradeLatestTarget?.agent.name ?? "Agent",
                version: upgradeLatestTarget?.version ?? "",
              })}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {t("dialogs.confirmUpgradeToLatestDescription", {
                name: upgradeLatestTarget?.agent.name ?? "Agent",
                recommendedVersion:
                  upgradeLatestTarget?.agent.registry_version ?? "",
              })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>{t("actions.cancel")}</AlertDialogCancel>
            <Button
              onClick={confirmUpgradeLatest}
              disabled={anyBinaryActionBusy}
            >
              <Wrench className="h-3.5 w-3.5" />
              {t("actions.upgrade")}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {diagnosticsTarget !== null && (
        <AgentDiagnosticsDialog
          open
          onOpenChange={(open) => {
            if (!open) setDiagnosticsTarget(null)
          }}
          agentType={diagnosticsTarget.agentType}
          instance={diagnosticsTarget.instance}
        />
      )}

      {signInInstance !== null && (
        <AgentSignInDialog
          instance={signInInstance}
          open
          onOpenChange={(open) => {
            if (open) return
            setSignInInstance(null)
            void refreshReadiness(signInInstance)
          }}
        />
      )}

      <AlertDialog
        open={leaveTarget !== null}
        onOpenChange={(open) => {
          if (!open && pageSaving === null) setLeaveTarget(null)
        }}
      >
        <AlertDialogContent size="sm">
          <AlertDialogHeader>
            <AlertDialogTitle>
              {t("saveBar.leaveTitle", { name: selectedAgent?.name ?? "" })}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {t("saveBar.leaveDescription")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={pageSaving !== null}>
              {t("saveBar.leaveCancel")}
            </AlertDialogCancel>
            <Button
              variant="outline"
              disabled={pageSaving !== null}
              onClick={() => void leaveAgent(false)}
            >
              {t("saveBar.leaveDiscard")}
            </Button>
            <Button
              disabled={pageSaving !== null}
              onClick={() => void leaveAgent(true)}
            >
              {pageSaving !== null ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Save className="h-3.5 w-3.5" />
              )}
              {t("saveBar.leaveSave")}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <OpencodePluginsModal
        open={pluginModalOpen}
        onOpenChange={setPluginModalOpen}
        onCompleted={() => {
          if (pluginModalAgent) {
            runPreflight(pluginModalAgent)
          }
          setPluginModalAgent(null)
        }}
      />
    </>
  )

  const instructionsPath = selectedAgent?.system_instructions_file_path ?? null
  const { dir: instructionsDir, name: instructionsFile } =
    splitInstructionsPath(instructionsPath ?? "")
  const selectedReadiness = selectedAgent
    ? readinessOf(selectedAgent.agent_type)
    : null
  // Which copy of its CLI a native agent starts is the user's choice: one of
  // their own, Codeg's, or, after either choice, whichever Codeg finds. The
  // readiness row above names one fix; what it already offers is not repeated.
  const selectedCopyChoices =
    selectedAgent?.distribution_type === "native" && selectedReadiness
      ? (["choose_binary", "use_managed", "use_automatic"] as const).filter(
          (fix) => {
            if (fix === selectedReadiness.fix) return false
            if (fix === "use_managed") {
              return selectedReadiness.source?.origin === "mine"
            }
            return fix === "choose_binary" || !!selectedReadiness.source_chosen
          }
        )
      : []
  const detailSections = selectedAgent
    ? agentSettingsSectionsFor(selectedAgent.agent_type, {
        instructionsFile: instructionsPath,
      })
    : []

  // What each section of the selected agent's page holds. Which sections an
  // agent has, and their order, is the registry's (`agentSettingsSectionsFor`);
  // this only fills them, agent by agent. Every field edits the one draft the
  // page's save bar stores.
  const sectionContent: Partial<Record<AgentSettingsSectionId, ReactNode>> =
    selectedAgent && selectedDraft
      ? {
          overview: (
            <>
              {selectedReadiness ? (
                <ReadinessRow
                  snapshot={selectedReadiness}
                  name={selectedAgent.name}
                  busy={Boolean(readiness.busy[selectedReadiness.instance])}
                  error={readiness.errors[selectedReadiness.instance] ?? null}
                  onFix={(fix) =>
                    handleReadinessFix(selectedReadiness.instance, fix)
                  }
                  onCancelInstall={() =>
                    readiness.cancelInstall(selectedReadiness.instance)
                  }
                />
              ) : null}
              <div className="space-y-2">
                {selectedCurrent?.error && (
                  <div className="rounded-md border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-400 flex items-start gap-2">
                    <AlertCircle className="h-3.5 w-3.5 mt-0.5 shrink-0" />
                    <span className="break-all">{selectedCurrent.error}</span>
                  </div>
                )}
                <div className="flex items-center justify-between gap-2">
                  <div className="text-2xs text-muted-foreground flex items-center gap-1">
                    <CheckCircle2 className="h-3 w-3" />
                    {t("preflight.count", { count: selectedChecks.length })}
                  </div>
                  <Button
                    type="button"
                    variant="outline"
                    size="xs"
                    onClick={() =>
                      setDiagnosticsTarget({
                        agentType: selectedAgent.agent_type,
                        instance: formatAgentInstanceId(
                          selectedAgent.agent_type
                        ),
                      })
                    }
                  >
                    <Stethoscope className="h-3.5 w-3.5" />
                    {t("actions.diagnose")}
                  </Button>
                </div>
                {selectedChecks.length > 0 ? (
                  selectedChecks.map((check) =>
                    renderCheck(selectedAgent, check)
                  )
                ) : (
                  <div className="text-xs text-muted-foreground">
                    {t("preflight.notRun")}
                  </div>
                )}
                {installStream.status !== "idle" &&
                  streamAgentType === selectedAgent.agent_type && (
                    <div className="mt-2 rounded-md border bg-muted/50 text-muted-foreground p-3 max-h-[12.5rem] overflow-y-auto font-mono text-2xs leading-relaxed">
                      {installStream.logs.map((line, i) => (
                        <div
                          key={i}
                          className={
                            line.startsWith("ERROR:") ? "text-destructive" : ""
                          }
                        >
                          {line}
                        </div>
                      ))}
                      <div ref={installLogEndRef} />
                    </div>
                  )}
                {selectedCopyChoices.length > 0 && selectedReadiness && (
                  <div className="flex flex-wrap justify-end gap-2">
                    {selectedCopyChoices.map((fix) => (
                      <Button
                        key={fix}
                        type="button"
                        variant="outline"
                        size="xs"
                        disabled={Boolean(
                          readiness.busy[selectedReadiness.instance]
                        )}
                        onClick={() =>
                          handleReadinessFix(selectedReadiness.instance, fix)
                        }
                      >
                        {tReadiness(READINESS_FIX_KEY[fix])}
                      </Button>
                    ))}
                  </div>
                )}
              </div>
              {isCustomAgentType(selectedAgent.agent_type) && (
                <AgentPanelCard
                  icon={Pencil}
                  title={t("customAgentEdit")}
                  description={t("customAgentEditHint")}
                  control={
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() =>
                        setEditCustomAgentId(
                          customAgentId(selectedAgent.agent_type)
                        )
                      }
                    >
                      <Pencil className="h-3.5 w-3.5" />
                      {t("customAgentEdit")}
                    </Button>
                  }
                />
              )}
            </>
          ),
          accounts: <AgentAccountsSection kind={selectedAgent.agent_type} />,
          provider: (
            <AgentProviderSection
              kind={selectedAgent.agent_type}
              name={selectedAgent.name}
            >
              {selectedAgent.agent_type === "codex" ? (
                <>
                  <AgentPanelCard>
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {t("codex.authMode")}
                      </label>
                      <Select
                        value={selectedDraft.codexAuthMode}
                        onValueChange={(value) => {
                          if (
                            CODEX_AUTH_MODES.includes(value as CodexAuthMode)
                          ) {
                            handleCodexAuthModeChange(value as CodexAuthMode)
                          }
                        }}
                      >
                        <SelectTrigger className="w-full">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent align="start">
                          {CODEX_AUTH_MODES.map((mode) => (
                            <SelectItem key={mode} value={mode}>
                              {mode === "chatgpt_subscription"
                                ? t("authModeOfficialSubscription")
                                : mode === "model_provider"
                                  ? t("authModeModelProvider")
                                  : t("authModeCustomEndpoint")}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                      <p className="text-2xs text-muted-foreground">
                        {selectedDraft.codexAuthMode === "chatgpt_subscription"
                          ? t("codex.chatgptSubscriptionHint")
                          : selectedDraft.codexAuthMode === "model_provider"
                            ? t("modelProviderHint")
                            : t("authModeCustomEndpointHint")}
                      </p>
                    </div>

                    {selectedDraft.codexAuthMode === "chatgpt_subscription" && (
                      <div className="space-y-2">
                        {hasCodexChatgptTokens(
                          selectedDraft.codexAuthJsonText
                        ) &&
                          codexLoginStatus !== "polling" &&
                          codexLoginStatus !== "requesting" && (
                            <div className="flex items-center gap-1.5 text-xs text-green-600">
                              <CheckCircle2 className="h-3 w-3" />
                              {t("codex.loggedIn")}
                            </div>
                          )}
                        {codexLoginStatus === "idle" && (
                          <Button
                            onClick={handleCodexDeviceLogin}
                            size="sm"
                            variant="outline"
                          >
                            {hasCodexChatgptTokens(
                              selectedDraft.codexAuthJsonText
                            )
                              ? t("codex.loginRelogin")
                              : t("codex.loginButton")}
                          </Button>
                        )}
                        {codexLoginStatus === "requesting" && (
                          <div className="flex items-center gap-2 text-xs text-muted-foreground">
                            <Loader2 className="h-3 w-3 animate-spin" />
                            {t("codex.loginRequesting")}
                          </div>
                        )}
                        {codexLoginStatus === "polling" && codexDeviceCode && (
                          <div className="space-y-2 border-t pt-3">
                            <p className="text-xs">{t("codex.loginStep1")}</p>
                            <button
                              type="button"
                              className="text-xs text-primary underline cursor-pointer"
                              onClick={() =>
                                openUrl(codexDeviceCode.verificationUrl)
                              }
                            >
                              {codexDeviceCode.verificationUrl}
                            </button>
                            <p className="text-xs mt-1">
                              {t("codex.loginStep2")}
                            </p>
                            <div className="flex items-center gap-2">
                              <code className="rounded bg-muted px-2 py-1 text-sm font-mono font-bold tracking-widest">
                                {codexDeviceCode.userCode}
                              </code>
                              <Button
                                size="sm"
                                variant="ghost"
                                className="h-7 w-7 p-0"
                                onClick={async () => {
                                  const ok = await copyTextToClipboard(
                                    codexDeviceCode.userCode
                                  )
                                  if (ok) {
                                    toast.success(t("codex.loginCodeCopied"))
                                  }
                                }}
                              >
                                <Copy className="h-3 w-3" />
                              </Button>
                            </div>
                            <div className="flex items-center gap-2 text-xs text-muted-foreground mt-1">
                              <Loader2 className="h-3 w-3 animate-spin" />
                              {t("codex.loginPolling")}
                            </div>
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={cancelCodexDeviceLogin}
                            >
                              {t("codex.loginCancel")}
                            </Button>
                          </div>
                        )}
                        {codexLoginStatus === "success" && (
                          <div className="flex items-center gap-1.5 text-xs text-green-600">
                            <CheckCircle2 className="h-3 w-3" />
                            {t("codex.loginSuccess")}
                          </div>
                        )}
                        {codexLoginStatus === "error" && (
                          <div className="space-y-1.5">
                            <p className="text-xs text-destructive">
                              {t("codex.loginFailed", {
                                message: codexLoginError ?? "Unknown error",
                              })}
                            </p>
                            <Button
                              onClick={handleCodexDeviceLogin}
                              size="sm"
                              variant="outline"
                            >
                              {t("codex.loginRetry")}
                            </Button>
                          </div>
                        )}
                      </div>
                    )}

                    {selectedDraft.codexAuthMode === "model_provider" && (
                      <ProviderBindingSelect
                        value={selectedDraft.modelProviderId}
                        providers={selectedModelProviders}
                        onChange={handleModelProviderSelect}
                      />
                    )}

                    {(selectedDraft.codexAuthMode === "api_key" ||
                      selectedDraft.codexAuthMode === "model_provider") && (
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("codex.apiUrlLabel")}
                        </label>
                        <Input
                          value={selectedDraft.apiBaseUrl}
                          readOnly={
                            selectedDraft.codexAuthMode === "model_provider"
                          }
                          onChange={(event) => {
                            handleCodexImportantConfigChange(
                              "apiBaseUrl",
                              event.target.value
                            )
                          }}
                          placeholder="https://api.openai.com/v1"
                        />
                      </div>
                    )}

                    {(selectedDraft.codexAuthMode === "api_key" ||
                      selectedDraft.codexAuthMode === "model_provider") && (
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("codex.apiKeyLabel")}
                        </label>
                        <div className="flex items-center gap-2">
                          <Input
                            type={
                              showApiKeys[selectedAgent.agent_type]
                                ? "text"
                                : "password"
                            }
                            value={selectedDraft.apiKey}
                            readOnly={
                              selectedDraft.codexAuthMode === "model_provider"
                            }
                            onChange={(event) => {
                              handleCodexImportantConfigChange(
                                "apiKey",
                                event.target.value
                              )
                            }}
                            placeholder="sk-..."
                          />
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() => {
                              setShowApiKeys((prev) => ({
                                ...prev,
                                [selectedAgent.agent_type]:
                                  !prev[selectedAgent.agent_type],
                              }))
                            }}
                            title={
                              showApiKeys[selectedAgent.agent_type]
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                            aria-label={
                              showApiKeys[selectedAgent.agent_type]
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                          >
                            {showApiKeys[selectedAgent.agent_type] ? (
                              <EyeOff className="h-3.5 w-3.5" />
                            ) : (
                              <Eye className="h-3.5 w-3.5" />
                            )}
                          </Button>
                        </div>
                      </div>
                    )}
                  </AgentPanelCard>

                  {/* `supports_websockets` on the configured provider — the
                      only WebSocket knob since codex 0.116.0. Official
                      Subscription runs on the built-in OpenAI provider,
                      which already uses WebSockets and cannot be
                      reconfigured; see codexWebsocketSwitchApplies. */}
                  {codexWebsocketSwitchApplies(
                    selectedDraft.codexAuthMode,
                    selectedDraft.codexModelProvider
                  ) ? (
                    <AgentPanelCard
                      title={t("codex.enableWebsocket")}
                      description={t("codex.enableWebsocketHint")}
                      htmlFor="codex-enable-websocket"
                      control={
                        <Switch
                          id="codex-enable-websocket"
                          checked={selectedDraft.codexSupportsWebsockets}
                          onCheckedChange={handleCodexSupportsWebsocketsChange}
                          aria-label={t("codex.enableWebsocketAria")}
                        />
                      }
                    />
                  ) : null}
                </>
              ) : selectedAgent.agent_type === "gemini" ? (
                <AgentPanelCard
                  title={t("gemini.authConfig")}
                  description={t("gemini.authConfigDescription")}
                >
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      {t("gemini.authMode")}
                    </label>
                    <Select
                      value={selectedDraft.geminiAuthMode}
                      onValueChange={(value) => {
                        if (
                          GEMINI_AUTH_MODES.includes(value as GeminiAuthMode)
                        ) {
                          handleGeminiAuthModeChange(value as GeminiAuthMode)
                        }
                      }}
                    >
                      <SelectTrigger className="w-full">
                        <SelectValue placeholder={t("gemini.selectAuthMode")} />
                      </SelectTrigger>
                      <SelectContent align="start">
                        {GEMINI_AUTH_MODES.map((mode) => (
                          <SelectItem key={mode} value={mode}>
                            {geminiAuthModeLabel(mode)}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                    <p className="text-2xs text-muted-foreground">
                      {geminiAuthModeHint(selectedDraft.geminiAuthMode)}
                    </p>
                  </div>

                  {selectedDraft.geminiAuthMode === "model_provider" && (
                    <ProviderBindingSelect
                      value={selectedDraft.modelProviderId}
                      providers={selectedModelProviders}
                      onChange={handleModelProviderSelect}
                    />
                  )}

                  {(selectedDraft.geminiAuthMode === "custom" ||
                    selectedDraft.geminiAuthMode === "model_provider") && (
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        GOOGLE_GEMINI_BASE_URL
                      </label>
                      <Input
                        value={selectedDraft.apiBaseUrl}
                        readOnly={
                          selectedDraft.geminiAuthMode === "model_provider"
                        }
                        onChange={(event) => {
                          handleGeminiFieldChange(
                            "apiBaseUrl",
                            event.target.value
                          )
                        }}
                        placeholder="https://your-gemini-endpoint.example.com"
                      />
                    </div>
                  )}

                  {(selectedDraft.geminiAuthMode === "custom" ||
                    selectedDraft.geminiAuthMode === "gemini_api_key" ||
                    selectedDraft.geminiAuthMode === "model_provider" ||
                    selectedDraft.geminiAuthMode === "vertex_api_key") && (
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {selectedDraft.geminiAuthMode === "vertex_api_key"
                          ? "GOOGLE_API_KEY"
                          : "GEMINI_API_KEY"}
                      </label>
                      <div className="flex items-center gap-2">
                        <Input
                          type={
                            showApiKeys[selectedAgent.agent_type]
                              ? "text"
                              : "password"
                          }
                          value={
                            selectedDraft.geminiAuthMode === "vertex_api_key"
                              ? selectedDraft.googleApiKey
                              : selectedDraft.geminiApiKey
                          }
                          readOnly={
                            selectedDraft.geminiAuthMode === "model_provider"
                          }
                          onChange={(event) => {
                            if (
                              selectedDraft.geminiAuthMode === "vertex_api_key"
                            ) {
                              handleGeminiFieldChange(
                                "googleApiKey",
                                event.target.value
                              )
                              return
                            }
                            handleGeminiFieldChange(
                              "geminiApiKey",
                              event.target.value
                            )
                          }}
                          placeholder="AIza..."
                        />
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          onClick={() => {
                            setShowApiKeys((prev) => ({
                              ...prev,
                              [selectedAgent.agent_type]:
                                !prev[selectedAgent.agent_type],
                            }))
                          }}
                          title={
                            showApiKeys[selectedAgent.agent_type]
                              ? t("actions.hideKey")
                              : t("actions.showKey")
                          }
                          aria-label={
                            showApiKeys[selectedAgent.agent_type]
                              ? t("actions.hideKey")
                              : t("actions.showKey")
                          }
                        >
                          {showApiKeys[selectedAgent.agent_type] ? (
                            <EyeOff className="h-3.5 w-3.5" />
                          ) : (
                            <Eye className="h-3.5 w-3.5" />
                          )}
                        </Button>
                      </div>
                    </div>
                  )}

                  {(selectedDraft.geminiAuthMode === "vertex_adc" ||
                    selectedDraft.geminiAuthMode === "vertex_service_account" ||
                    selectedDraft.geminiAuthMode === "vertex_api_key") && (
                    <div className="grid gap-3 md:grid-cols-2">
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          GOOGLE_CLOUD_PROJECT
                        </label>
                        <Input
                          value={selectedDraft.googleCloudProject}
                          onChange={(event) => {
                            handleGeminiFieldChange(
                              "googleCloudProject",
                              event.target.value
                            )
                          }}
                          placeholder="my-gcp-project-id"
                        />
                      </div>
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          GOOGLE_CLOUD_LOCATION
                        </label>
                        <Input
                          value={selectedDraft.googleCloudLocation}
                          onChange={(event) => {
                            handleGeminiFieldChange(
                              "googleCloudLocation",
                              event.target.value
                            )
                          }}
                          placeholder="global / us-central1"
                        />
                      </div>
                    </div>
                  )}

                  {selectedDraft.geminiAuthMode ===
                    "vertex_service_account" && (
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        GOOGLE_APPLICATION_CREDENTIALS
                      </label>
                      <Input
                        value={selectedDraft.googleApplicationCredentials}
                        onChange={(event) => {
                          handleGeminiFieldChange(
                            "googleApplicationCredentials",
                            event.target.value
                          )
                        }}
                        placeholder="/path/to/service-account.json"
                      />
                    </div>
                  )}

                  <div className="flex justify-start">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={() => {
                        openUrl(
                          "https://geminicli.com/docs/get-started/authentication/"
                        ).catch((err) => {
                          console.error(
                            "[Settings] open gemini auth doc failed:",
                            err
                          )
                        })
                      }}
                    >
                      {t("gemini.viewAuthDoc")}
                    </Button>
                  </div>
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "open_code" ? (
                <AgentPanelCard
                  title={t("openCode.providerManagement")}
                  control={
                    <div className="text-2xs text-muted-foreground">
                      {t("openCode.providerCount", {
                        count: selectedOpenCodeConfig?.providerIds.length ?? 0,
                      })}
                    </div>
                  }
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      type="button"
                      size="sm"
                      onClick={() => {
                        setOpenCodeEditProviderId(null)
                        setOpenCodeConnectOpen(true)
                      }}
                    >
                      <Plug className="h-3.5 w-3.5" />
                      {t("openCode.connectProvider")}
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={() => {
                        void handleOpenCodeRefreshCatalog()
                      }}
                      disabled={openCodeCatalogLoading}
                      title={t("openCode.refreshCatalog")}
                    >
                      <RefreshCw
                        className={cn(
                          "h-3.5 w-3.5",
                          openCodeCatalogLoading && "animate-spin"
                        )}
                      />
                      {t("openCode.refreshCatalog")}
                    </Button>
                    {((openCodeCatalogLoading &&
                      openCodeCatalog.length === 0) ||
                      openCodeIntegrationsLoading) && (
                      <span className="inline-flex items-center gap-1 text-2xs text-muted-foreground">
                        <Loader2 className="h-3 w-3 animate-spin" />
                        {t("openCode.connect.loading")}
                      </span>
                    )}
                  </div>

                  {!selectedOpenCodeInstalled ? (
                    <p className="rounded-md border border-amber-500/30 bg-amber-500/5 px-2.5 py-1.5 text-2xs text-amber-500">
                      {t("openCode.credentialsNeedInstall")}
                    </p>
                  ) : (
                    openCodeIntegrationsError && (
                      <p className="rounded-md border border-amber-500/30 bg-amber-500/5 px-2.5 py-1.5 text-2xs text-amber-500">
                        {openCodeIntegrationsError}
                      </p>
                    )
                  )}

                  {openCodeWellKnownConnected.length === 0 ? (
                    <div className="text-2xs text-muted-foreground">
                      {t("openCode.noConnectedProviders")}
                    </div>
                  ) : (
                    <div className="space-y-1.5">
                      <label className="text-2xs font-medium">
                        {t("openCode.connectedProviders")}
                      </label>
                      <div className="space-y-1.5">
                        {openCodeWellKnownConnected.map((provider) => (
                          <div
                            key={provider.id}
                            className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/20 px-2.5 py-1.5"
                          >
                            <div className="flex min-w-0 flex-1 items-center gap-2">
                              <span className="truncate text-xs font-medium">
                                {provider.name}
                              </span>
                              <span className="text-3xs text-muted-foreground">
                                {provider.id}
                              </span>
                              <Badge
                                variant="outline"
                                className="text-3xs"
                                title={provider.statusMessage ?? undefined}
                              >
                                {provider.connection === "oauth"
                                  ? t("openCode.authKindOauth")
                                  : provider.connection === "env"
                                    ? t("openCode.authKindEnv", {
                                        name: provider.envName ?? "",
                                      })
                                    : provider.connection === "none"
                                      ? t("openCode.authKindNone")
                                      : t("openCode.authKindApi")}
                              </Badge>
                              {provider.statusMessage && (
                                <span className="truncate text-3xs text-amber-500">
                                  {provider.statusMessage}
                                </span>
                              )}
                              {openCodeCredentialBusy === provider.id && (
                                <Loader2 className="h-3 w-3 animate-spin text-muted-foreground" />
                              )}
                              {!provider.inCatalog && (
                                <Badge variant="secondary" className="text-3xs">
                                  {t("openCode.customBadge")}
                                </Badge>
                              )}
                            </div>
                            <div className="flex items-center gap-2.5">
                              <Switch
                                checked={provider.enabled}
                                onCheckedChange={(checked) => {
                                  void handleOpenCodeToggleEnabled(
                                    provider.id,
                                    checked
                                  )
                                }}
                                aria-label={t("openCode.providerEnabledState", {
                                  providerId: provider.id,
                                })}
                              />
                              {provider.connection !== "oauth" &&
                                provider.connection !== "external" && (
                                  <Button
                                    type="button"
                                    size="xs"
                                    variant="ghost"
                                    disabled={openCodeCredentialBusy !== null}
                                    onClick={() => {
                                      // Top list is models.dev only → the
                                      // guided dialog edits the key/base URL.
                                      setOpenCodeEditProviderId(provider.id)
                                      setOpenCodeConnectOpen(true)
                                    }}
                                  >
                                    {t("openCode.editConfig")}
                                  </Button>
                                )}
                              <Button
                                type="button"
                                size="xs"
                                variant="outline"
                                // An environment variable is not codeg's
                                // to remove; it is unset where it is set.
                                disabled={
                                  openCodeCredentialBusy !== null ||
                                  (provider.credentialCount === 0 &&
                                    !provider.hasConfigBlock)
                                }
                                title={
                                  provider.credentialCount === 0 &&
                                  provider.envName
                                    ? t("openCode.envConnectionHint", {
                                        name: provider.envName,
                                      })
                                    : undefined
                                }
                                onClick={() => {
                                  void handleOpenCodeDisconnect(
                                    provider.id,
                                    provider.hasConfigBlock
                                  )
                                }}
                              >
                                {t("openCode.disconnect")}
                              </Button>
                            </div>
                          </div>
                        ))}
                      </div>
                    </div>
                  )}

                  <OpenCodeConnectDialog
                    open={openCodeConnectOpen}
                    onOpenChange={(o) => {
                      setOpenCodeConnectOpen(o)
                      if (!o) setOpenCodeEditProviderId(null)
                    }}
                    integrations={openCodeIntegrations}
                    integrationsLoading={openCodeIntegrationsLoading}
                    integrationsError={
                      selectedOpenCodeInstalled
                        ? openCodeIntegrationsError
                        : t("openCode.credentialsNeedInstall")
                    }
                    catalog={openCodeCatalog}
                    editProviderId={openCodeEditProviderId}
                    editBaseUrl={
                      (openCodeEditProviderId &&
                        selectedOpenCodeConfig?.providers[
                          openCodeEditProviderId
                        ]?.baseUrl) ||
                      ""
                    }
                    baseUrlEditable={(id) => openCodeCatalogIds.has(id)}
                    onConnect={applyOpenCodeConnect}
                  />

                  <OpenCodeCustomProviderDialog
                    open={openCodeCustomOpen}
                    onOpenChange={setOpenCodeCustomOpen}
                    existingProviderIds={
                      selectedOpenCodeConfig?.providerIds ?? []
                    }
                    catalogIds={openCodeCatalog.map((p) => p.id)}
                    onSubmit={applyOpenCodeCustomProvider}
                  />

                  <div className="space-y-1 border-t pt-2">
                    <div className="flex items-center justify-between gap-2">
                      <div className="text-2xs font-medium text-muted-foreground">
                        {t("openCode.advancedProviderConfig")}
                      </div>
                      <Button
                        type="button"
                        size="xs"
                        variant="outline"
                        onClick={() => setOpenCodeCustomOpen(true)}
                        disabled={
                          openCodeCatalogLoading || !openCodeCatalogReady
                        }
                        title={
                          openCodeCatalogLoading || !openCodeCatalogReady
                            ? t("openCode.connect.loading")
                            : undefined
                        }
                      >
                        <Plus className="h-3.5 w-3.5" />
                        {t("openCode.addCustomProvider")}
                      </Button>
                    </div>
                    <p className="text-3xs text-muted-foreground">
                      {t("openCode.customProviderConfigHint")}
                    </p>
                  </div>

                  {openCodeCustomProviderIds.length === 0 ? (
                    <div className="text-2xs text-muted-foreground">
                      {t("openCode.emptyProvider")}
                    </div>
                  ) : (
                    <div className="space-y-2">
                      {openCodeCustomProviderIds.map((providerId) => {
                        if (!selectedOpenCodeConfig) return null
                        const provider =
                          selectedOpenCodeConfig.providers[providerId]
                        if (!provider) return null
                        const expanded = openCodeProviderId === providerId
                        const isDisabled = !provider.enabled
                        const connection = openCodeConnectedById.get(providerId)
                        return (
                          <Collapsible
                            key={providerId}
                            open={expanded}
                            onOpenChange={(open) => {
                              setOpenCodeProviderId(open ? providerId : "")
                            }}
                          >
                            <div className="rounded-md border bg-muted/20">
                              <div className="flex items-center justify-between gap-2 px-2.5 py-2">
                                <button
                                  type="button"
                                  className="flex min-w-0 flex-1 items-center gap-2 text-left"
                                  onClick={() => {
                                    setOpenCodeProviderId((current) =>
                                      current === providerId ? "" : providerId
                                    )
                                  }}
                                >
                                  <ChevronDown
                                    className={cn(
                                      "h-3.5 w-3.5 shrink-0 text-muted-foreground transition-transform",
                                      expanded && "rotate-180"
                                    )}
                                  />
                                  <span className="truncate text-xs font-medium">
                                    {providerId}
                                  </span>
                                  <span className="text-2xs text-muted-foreground">
                                    models: {provider.modelCount}
                                  </span>
                                </button>
                                <div className="flex items-center gap-3">
                                  <span className="text-2xs text-muted-foreground">
                                    {isDisabled
                                      ? t("status.disabled")
                                      : t("status.enabled")}
                                  </span>
                                  <Switch
                                    checked={!isDisabled}
                                    onCheckedChange={(checked) => {
                                      handleOpenCodeProviderStatusChange(
                                        providerId,
                                        checked
                                      )
                                    }}
                                    aria-label={t(
                                      "openCode.providerEnabledState",
                                      { providerId }
                                    )}
                                    title={
                                      isDisabled
                                        ? t("actions.clickEnable", {
                                            name: providerId,
                                          })
                                        : t("actions.clickDisable", {
                                            name: providerId,
                                          })
                                    }
                                  />
                                  <Button
                                    type="button"
                                    size="xs"
                                    variant="outline"
                                    onClick={() => {
                                      setOpenCodeDeleteProviderId(providerId)
                                    }}
                                  >
                                    {t("actions.delete")}
                                  </Button>
                                </div>
                              </div>

                              <CollapsibleContent className="px-2.5 pb-2.5">
                                <div className="grid gap-3 border-t pt-2.5 md:grid-cols-2">
                                  <div className="space-y-1.5">
                                    <label className="text-2xs text-muted-foreground">
                                      provider.name
                                    </label>
                                    <Input
                                      value={provider.name}
                                      onChange={(event) => {
                                        handleOpenCodeProviderFieldChange(
                                          providerId,
                                          "name",
                                          event.target.value
                                        )
                                      }}
                                      placeholder="My Provider"
                                    />
                                  </div>
                                  <div className="space-y-1.5">
                                    <label className="text-2xs text-muted-foreground">
                                      {provider.shape === "native"
                                        ? "package"
                                        : "npm"}
                                    </label>
                                    <Select
                                      value={
                                        provider.npm.trim()
                                          ? provider.npm
                                          : OPENCODE_PROVIDER_NPM_OPTIONS[0]
                                              .value
                                      }
                                      onValueChange={(value) => {
                                        handleOpenCodeProviderFieldChange(
                                          providerId,
                                          "npm",
                                          value
                                        )
                                      }}
                                    >
                                      <SelectTrigger className="w-full">
                                        <SelectValue
                                          placeholder={t(
                                            "openCode.selectProviderNpm"
                                          )}
                                        />
                                      </SelectTrigger>
                                      <SelectContent align="start">
                                        {buildOpenCodeNpmOptions(
                                          provider.npm
                                        ).map((npmOption) => (
                                          <SelectItem
                                            key={npmOption}
                                            value={npmOption}
                                          >
                                            {npmOption}
                                          </SelectItem>
                                        ))}
                                      </SelectContent>
                                    </Select>
                                  </div>
                                  <div className="space-y-1.5">
                                    <label className="text-2xs text-muted-foreground">
                                      {provider.shape === "native"
                                        ? "settings.baseURL"
                                        : "options.baseURL"}
                                    </label>
                                    <Input
                                      value={provider.baseUrl}
                                      onChange={(event) => {
                                        handleOpenCodeProviderFieldChange(
                                          providerId,
                                          "baseURL",
                                          event.target.value
                                        )
                                      }}
                                      placeholder="https://api.example.com/v1"
                                    />
                                  </div>
                                  <div className="space-y-1.5">
                                    <label className="text-2xs text-muted-foreground">
                                      {t("openCode.connect.apiKey")}
                                    </label>
                                    <div className="flex items-center gap-2">
                                      <span className="min-w-0 flex-1 truncate text-2xs text-muted-foreground">
                                        {connection?.connection === "env"
                                          ? t("openCode.authKindEnv", {
                                              name: connection.envName ?? "",
                                            })
                                          : (connection?.credentialCount ?? 0) >
                                              0
                                            ? t("openCode.keyStored")
                                            : t("openCode.keyMissing")}
                                      </span>
                                      <Button
                                        type="button"
                                        variant="outline"
                                        size="sm"
                                        disabled={
                                          !selectedOpenCodeInstalled ||
                                          openCodeCredentialBusy !== null
                                        }
                                        onClick={() => {
                                          setOpenCodeEditProviderId(providerId)
                                          setOpenCodeConnectOpen(true)
                                        }}
                                      >
                                        {openCodeCredentialBusy ===
                                        providerId ? (
                                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                                        ) : (
                                          <Plug className="h-3.5 w-3.5" />
                                        )}
                                        {t("openCode.setApiKey")}
                                      </Button>
                                    </div>
                                  </div>
                                </div>
                                <Collapsible
                                  open={Boolean(
                                    openCodeModelConfigExpanded[providerId]
                                  )}
                                  onOpenChange={(open) => {
                                    setOpenCodeModelConfigExpanded((prev) => ({
                                      ...prev,
                                      [providerId]: open,
                                    }))
                                  }}
                                >
                                  <div className="mt-3 border-t pt-3">
                                    <button
                                      type="button"
                                      className="flex w-full items-center justify-between gap-2 text-left"
                                      onClick={() => {
                                        setOpenCodeModelConfigExpanded(
                                          (prev) => ({
                                            ...prev,
                                            [providerId]: !prev[providerId],
                                          })
                                        )
                                      }}
                                    >
                                      <div className="flex items-center gap-2">
                                        <ChevronDown
                                          className={cn(
                                            "h-3.5 w-3.5 shrink-0 text-muted-foreground transition-transform",
                                            openCodeModelConfigExpanded[
                                              providerId
                                            ] && "rotate-180"
                                          )}
                                        />
                                        <span className="text-2xs font-medium">
                                          {t("openCode.modelManagement")}
                                        </span>
                                      </div>
                                      <span className="text-2xs text-muted-foreground">
                                        {t("openCode.modelCount", {
                                          count: provider.modelCount,
                                        })}
                                      </span>
                                    </button>
                                    <CollapsibleContent className="pt-2">
                                      <p className="text-2xs text-muted-foreground">
                                        {t("openCode.modelDescription")}
                                      </p>

                                      <div className="mt-2 flex flex-wrap items-center gap-2">
                                        <Input
                                          value={
                                            openCodeNewModelIds[providerId] ??
                                            ""
                                          }
                                          onChange={(event) => {
                                            handleOpenCodeModelDraftChange(
                                              providerId,
                                              event.target.value
                                            )
                                          }}
                                          className="w-full sm:w-[15rem]"
                                          placeholder="new-model-id"
                                        />
                                        <Button
                                          type="button"
                                          size="sm"
                                          variant="outline"
                                          onClick={() => {
                                            handleOpenCodeAddModel(providerId)
                                          }}
                                        >
                                          {t("openCode.addModel")}
                                        </Button>
                                        {openCodeModelsProtocol(
                                          provider.npm
                                        ) && (
                                          <ProviderModelsPicker
                                            input={{
                                              protocol:
                                                openCodeModelsProtocol(
                                                  provider.npm
                                                ) ?? "openai",
                                              baseUrl: provider.baseUrl,
                                              // The key stays in
                                              // OpenCode's credential
                                              // store; the backend reads
                                              // it there to ask.
                                              storedKey:
                                                (connection?.credentialCount ??
                                                  0) > 0
                                                  ? {
                                                      kind: "opencodeCredential",
                                                      integrationId: providerId,
                                                    }
                                                  : null,
                                            }}
                                            configured={provider.modelIds}
                                            onConfirm={(ids) =>
                                              handleOpenCodeSetModels(
                                                providerId,
                                                ids
                                              )
                                            }
                                          />
                                        )}
                                      </div>

                                      {provider.modelIds.length === 0 ? (
                                        <div className="mt-2 text-2xs text-muted-foreground">
                                          {t("openCode.emptyModel")}
                                        </div>
                                      ) : (
                                        <div className="mt-2 space-y-1">
                                          <div className="flex items-center gap-2 px-1 text-3xs text-muted-foreground">
                                            <div className="min-w-0 flex-1">
                                              {t("openCode.modelId")}
                                            </div>
                                            <div className="min-w-0 flex-1">
                                              {t("openCode.modelName")}
                                            </div>
                                            <div className="size-8 shrink-0" />
                                          </div>
                                          {provider.modelIds.map((modelId) => {
                                            const model =
                                              provider.models[modelId]
                                            if (!model) return null
                                            const modelDraftKey = `${providerId}:${modelId}`
                                            return (
                                              <div
                                                key={`${providerId}:${modelId}`}
                                                className="flex items-center gap-2"
                                              >
                                                <Input
                                                  value={
                                                    openCodeModelIdDrafts[
                                                      modelDraftKey
                                                    ] ?? model.id
                                                  }
                                                  onChange={(event) => {
                                                    handleOpenCodeModelIdDraftChange(
                                                      providerId,
                                                      modelId,
                                                      event.target.value
                                                    )
                                                  }}
                                                  onBlur={() => {
                                                    handleOpenCodeModelIdCommit(
                                                      providerId,
                                                      modelId
                                                    )
                                                  }}
                                                  {...ime.props}
                                                  onKeyDown={(event) => {
                                                    if (ime.isComposing(event))
                                                      return
                                                    if (event.key === "Enter") {
                                                      event.preventDefault()
                                                      handleOpenCodeModelIdCommit(
                                                        providerId,
                                                        modelId
                                                      )
                                                      event.currentTarget.blur()
                                                      return
                                                    }
                                                    if (
                                                      event.key === "Escape"
                                                    ) {
                                                      setOpenCodeModelIdDrafts(
                                                        (prev) => {
                                                          if (
                                                            typeof prev[
                                                              modelDraftKey
                                                            ] === "undefined"
                                                          ) {
                                                            return prev
                                                          }
                                                          const next = {
                                                            ...prev,
                                                          }
                                                          delete next[
                                                            modelDraftKey
                                                          ]
                                                          return next
                                                        }
                                                      )
                                                      event.currentTarget.blur()
                                                    }
                                                  }}
                                                  className="h-8 min-w-0 flex-1"
                                                  placeholder="model.id"
                                                />
                                                <Input
                                                  value={model.name}
                                                  onChange={(event) => {
                                                    handleOpenCodeModelFieldChange(
                                                      providerId,
                                                      modelId,
                                                      event.target.value
                                                    )
                                                  }}
                                                  className="h-8 min-w-0 flex-1"
                                                  placeholder="model.name"
                                                />
                                                <Button
                                                  type="button"
                                                  size="icon-sm"
                                                  variant="ghost"
                                                  className="shrink-0 text-muted-foreground hover:text-destructive"
                                                  aria-label={t(
                                                    "openCode.deleteModel",
                                                    { modelId }
                                                  )}
                                                  title={t(
                                                    "openCode.deleteModel",
                                                    { modelId }
                                                  )}
                                                  onClick={() => {
                                                    handleOpenCodeRemoveModel(
                                                      providerId,
                                                      modelId
                                                    )
                                                  }}
                                                >
                                                  <Minus className="h-3.5 w-3.5" />
                                                </Button>
                                              </div>
                                            )
                                          })}
                                        </div>
                                      )}
                                    </CollapsibleContent>
                                  </div>
                                </Collapsible>
                              </CollapsibleContent>
                            </div>
                          </Collapsible>
                        )
                      })}
                    </div>
                  )}
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "cline" ? (
                <AgentPanelCard
                  title="Cline"
                  description={t("cline.configDescription")}
                >
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      Provider
                    </label>
                    <Select
                      value={selectedDraft.clineProvider}
                      onValueChange={(value) => {
                        handleClineFieldChange("clineProvider", value)
                      }}
                    >
                      <SelectTrigger className="h-8 text-xs">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectGroup>
                          <SelectLabel>{t("cline.signInGroup")}</SelectLabel>
                          {CLINE_SIGNIN_PROVIDERS.map((p) => (
                            <SelectItem key={p.value} value={p.value}>
                              {p.label}
                            </SelectItem>
                          ))}
                        </SelectGroup>
                        <SelectGroup>
                          <SelectLabel>{t("cline.byoGroup")}</SelectLabel>
                          {CLINE_BYO_PROVIDERS.map((p) => (
                            <SelectItem key={p.value} value={p.value}>
                              {p.label}
                            </SelectItem>
                          ))}
                        </SelectGroup>
                        {/* A provider configured outside codeg (e.g. `cline
                              auth bedrock`) keeps its own row, so opening this
                            panel can't silently retarget the store. */}
                        {!isClineSignInProvider(selectedDraft.clineProvider) &&
                          !CLINE_BYO_PROVIDERS.some(
                            (p) => p.value === selectedDraft.clineProvider
                          ) && (
                            <SelectGroup>
                              <SelectLabel>
                                {t("cline.externalGroup")}
                              </SelectLabel>
                              <SelectItem value={selectedDraft.clineProvider}>
                                {selectedDraft.clineProvider}
                              </SelectItem>
                            </SelectGroup>
                          )}
                      </SelectContent>
                    </Select>
                  </div>

                  {isClineSignInProvider(selectedDraft.clineProvider) ? (
                    // Sign-in: cline holds the credential, so there is nothing
                    // here to fill in — only the command that obtains it. The
                    // launch path deliberately exports no provider/key pair
                    // for these, leaving `tryRestoreAuth` to find the token.
                    <div className="space-y-1.5">
                      <p className="text-2xs text-muted-foreground">
                        {t("cline.signInHint")}
                      </p>
                      <div className="flex items-center gap-2">
                        <code className="flex-1 overflow-x-auto rounded bg-muted px-2 py-1 text-2xs font-mono whitespace-nowrap">
                          {clineAuthCommand(selectedDraft.clineProvider)}
                        </code>
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          className="h-7 w-7 shrink-0 p-0"
                          onClick={async () => {
                            const ok = await copyTextToClipboard(
                              clineAuthCommand(selectedDraft.clineProvider)
                            )
                            if (ok) toast.success(t("grok.commandCopied"))
                          }}
                          title={t("grok.copyCommand")}
                          aria-label={t("grok.copyCommand")}
                        >
                          <Copy className="h-3 w-3" />
                        </Button>
                      </div>
                    </div>
                  ) : (
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        API Key
                      </label>
                      <div className="flex items-center gap-2">
                        <Input
                          type={
                            showApiKeys[selectedAgent.agent_type]
                              ? "text"
                              : "password"
                          }
                          value={selectedDraft.clineApiKey}
                          onChange={(event) => {
                            handleClineFieldChange(
                              "clineApiKey",
                              event.target.value
                            )
                          }}
                          placeholder="sk-..."
                        />
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          onClick={() => {
                            setShowApiKeys((prev) => ({
                              ...prev,
                              [selectedAgent.agent_type]:
                                !prev[selectedAgent.agent_type],
                            }))
                          }}
                          title={
                            showApiKeys[selectedAgent.agent_type]
                              ? t("actions.hideApiKey")
                              : t("actions.showApiKey")
                          }
                          aria-label={
                            showApiKeys[selectedAgent.agent_type]
                              ? t("actions.hideApiKey")
                              : t("actions.showApiKey")
                          }
                        >
                          {showApiKeys[selectedAgent.agent_type] ? (
                            <EyeOff className="h-3.5 w-3.5" />
                          ) : (
                            <Eye className="h-3.5 w-3.5" />
                          )}
                        </Button>
                      </div>
                    </div>
                  )}

                  {/* Endpoint, like the key, is cline's own for a sign-in
                      provider — its account service, not something to point
                      elsewhere. */}
                  {!isClineSignInProvider(selectedDraft.clineProvider) && (
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        API URL
                      </label>
                      {/* Cline stores this as `settings.baseUrl`, which its
                          own schema validates as a full URL — and an
                          OpenAI-compatible endpoint wants the version suffix,
                          so the placeholder shows the whole shape. */}
                      <Input
                        value={selectedDraft.clineBaseUrl}
                        onChange={(event) => {
                          handleClineFieldChange(
                            "clineBaseUrl",
                            event.target.value
                          )
                        }}
                        placeholder="https://api.openai.com/v1"
                      />
                    </div>
                  )}
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "open_claw" ? (
                <AgentPanelCard
                  title={t("openClaw.gatewayConfig")}
                  description={t("openClaw.gatewayDescription")}
                >
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      Gateway URL
                    </label>
                    <Input
                      value={selectedDraft.openClawGatewayUrl}
                      onChange={(event) => {
                        handleOpenClawFieldChange(
                          "openClawGatewayUrl",
                          event.target.value
                        )
                      }}
                      placeholder="wss://gateway-host:18789"
                    />
                    <p className="text-2xs text-muted-foreground">
                      {t("openClaw.gatewayUrlHint")}
                    </p>
                  </div>

                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      Gateway Token
                    </label>
                    <div className="flex items-center gap-2">
                      <Input
                        type={
                          showApiKeys[selectedAgent.agent_type]
                            ? "text"
                            : "password"
                        }
                        value={selectedDraft.openClawGatewayToken}
                        onChange={(event) => {
                          handleOpenClawFieldChange(
                            "openClawGatewayToken",
                            event.target.value
                          )
                        }}
                        placeholder={t("openClaw.gatewayTokenPlaceholder")}
                      />
                      <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        onClick={() => {
                          setShowApiKeys((prev) => ({
                            ...prev,
                            [selectedAgent.agent_type]:
                              !prev[selectedAgent.agent_type],
                          }))
                        }}
                        title={
                          showApiKeys[selectedAgent.agent_type]
                            ? t("actions.hideToken")
                            : t("actions.showToken")
                        }
                        aria-label={
                          showApiKeys[selectedAgent.agent_type]
                            ? t("actions.hideToken")
                            : t("actions.showToken")
                        }
                      >
                        {showApiKeys[selectedAgent.agent_type] ? (
                          <EyeOff className="h-3.5 w-3.5" />
                        ) : (
                          <Eye className="h-3.5 w-3.5" />
                        )}
                      </Button>
                    </div>
                    <p className="text-2xs text-muted-foreground">
                      {t("openClaw.gatewayTokenHint")}
                    </p>
                  </div>

                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      Session Key
                    </label>
                    <Input
                      value={selectedDraft.openClawSessionKey}
                      onChange={(event) => {
                        handleOpenClawFieldChange(
                          "openClawSessionKey",
                          event.target.value
                        )
                      }}
                      placeholder="agent:main:main"
                    />
                    <p className="text-2xs text-muted-foreground">
                      {t("openClaw.sessionKeyHint")}
                    </p>
                  </div>
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "hermes" ? (
                <>
                  <AgentPanelCard>
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {t("hermes.providerLabel")}
                      </label>
                      <Select
                        value={selectedDraft.hermesProvider}
                        onValueChange={(value) =>
                          handleHermesFieldChange("hermesProvider", value)
                        }
                        disabled={selectedIsSavingConfig}
                      >
                        <SelectTrigger className="w-full">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent align="start">
                          {/* Preserve an existing config's provider in the list
                            even when it's outside the curated table, so the
                            dropdown shows the real value instead of going blank. */}
                          {selectedDraft.hermesProvider &&
                            !HERMES_PROVIDERS.some(
                              (p) => p.id === selectedDraft.hermesProvider
                            ) && (
                              <SelectItem value={selectedDraft.hermesProvider}>
                                {selectedDraft.hermesProvider}
                              </SelectItem>
                            )}
                          {(
                            [
                              ["apiKey", t("hermes.groupApiKey")],
                              ["oauth", t("hermes.groupOauth")],
                              ["aws", t("hermes.groupAws")],
                            ] as const
                          ).map(([kind, groupLabel]) => {
                            const items = HERMES_PROVIDERS.filter(
                              (p) => p.kind === kind
                            )
                            if (items.length === 0) return null
                            return (
                              <SelectGroup key={kind}>
                                <SelectLabel>{groupLabel}</SelectLabel>
                                {items.map((provider) => (
                                  <SelectItem
                                    key={provider.id}
                                    value={provider.id}
                                  >
                                    {provider.label}
                                  </SelectItem>
                                ))}
                              </SelectGroup>
                            )
                          })}
                        </SelectContent>
                      </Select>
                      <p className="text-2xs text-muted-foreground">
                        {t("hermes.providerHint")}
                      </p>
                    </div>

                    {selectedHermesProviderOption?.kind === "apiKey" && (
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          API Key
                        </label>
                        <div className="flex items-center gap-2">
                          <Input
                            type={
                              showApiKeys[selectedAgent.agent_type]
                                ? "text"
                                : "password"
                            }
                            value={selectedDraft.apiKey}
                            onChange={(event) =>
                              handleHermesFieldChange(
                                "apiKey",
                                event.target.value
                              )
                            }
                            placeholder="sk-..."
                            disabled={selectedIsSavingConfig}
                          />
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            onClick={() => {
                              setShowApiKeys((prev) => ({
                                ...prev,
                                [selectedAgent.agent_type]:
                                  !prev[selectedAgent.agent_type],
                              }))
                            }}
                            title={
                              showApiKeys[selectedAgent.agent_type]
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                            aria-label={
                              showApiKeys[selectedAgent.agent_type]
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                          >
                            {showApiKeys[selectedAgent.agent_type] ? (
                              <EyeOff className="h-3.5 w-3.5" />
                            ) : (
                              <Eye className="h-3.5 w-3.5" />
                            )}
                          </Button>
                        </div>
                        <p className="text-2xs text-muted-foreground">
                          {t("hermes.apiKeyHint")}
                        </p>
                      </div>
                    )}

                    {selectedHermesProviderOption?.needsBaseUrl && (
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          API URL
                        </label>
                        <Input
                          value={selectedDraft.apiBaseUrl}
                          onChange={(event) =>
                            handleHermesFieldChange(
                              "apiBaseUrl",
                              event.target.value
                            )
                          }
                          placeholder="https://api.example.com/v1"
                          disabled={selectedIsSavingConfig}
                        />
                      </div>
                    )}

                    {selectedHermesProviderOption?.kind === "oauth" && (
                      <p className="text-2xs text-muted-foreground">
                        {t("hermes.oauthHint")}
                      </p>
                    )}

                    {selectedHermesProviderOption?.kind === "aws" && (
                      <p className="text-2xs text-muted-foreground">
                        {t("hermes.awsHint")}
                      </p>
                    )}

                    {!selectedHermesProviderOption && (
                      <p className="text-2xs text-amber-600 dark:text-amber-500">
                        {t("hermes.unsupportedProvider")}
                      </p>
                    )}
                  </AgentPanelCard>

                  <AgentPanelCard
                    title={t("hermes.setupTitle")}
                    description={t("hermes.setupHint")}
                  >
                    {hermesCanUseNativeSetup && (
                      <div className="flex flex-wrap items-center gap-2">
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() =>
                            runHermesSetupCommand(
                              "setup",
                              selectedDraft.hermesSetupCommand
                            )
                          }
                        >
                          <Wrench className="h-3.5 w-3.5" />
                          {t("hermes.runSetup")}
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() =>
                            runHermesSetupCommand(
                              "model",
                              selectedDraft.hermesModelCommand
                            )
                          }
                        >
                          {t("hermes.configureModel")}
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={handleRevealHermesHome}
                        >
                          {t("hermes.openConfigFolder")}
                        </Button>
                      </div>
                    )}
                    {selectedDraft.hermesSetupCommand && (
                      <div className="flex items-center gap-2">
                        <code className="flex-1 overflow-x-auto rounded bg-muted px-2 py-1 text-2xs font-mono whitespace-nowrap">
                          {selectedDraft.hermesSetupCommand}
                        </code>
                        <Button
                          size="sm"
                          variant="ghost"
                          className="h-7 w-7 shrink-0 p-0"
                          onClick={async () => {
                            const ok = await copyTextToClipboard(
                              selectedDraft.hermesSetupCommand
                            )
                            if (ok) {
                              toast.success(t("hermes.commandCopied"))
                            }
                          }}
                          title={t("hermes.copyCommand")}
                          aria-label={t("hermes.copyCommand")}
                        >
                          <Copy className="h-3 w-3" />
                        </Button>
                      </div>
                    )}
                  </AgentPanelCard>
                </>
              ) : selectedAgent.agent_type === "code_buddy" ? (
                <CodeBuddyConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  onSave={(env, enabled) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      savedBindingOf(selectedAgent)
                    )
                  }
                />
              ) : selectedAgent.agent_type === "kiro" ? (
                <KiroConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  onSave={(env, enabled) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      savedBindingOf(selectedAgent),
                      // Both keys this panel owns, folded into the raw
                      // editor's draft. The enable switch and the generic env
                      // Save persist that draft WHOLESALE, so without this a
                      // switch from trust-all back to ask would be silently
                      // undone the next time either one fires. `undefined`
                      // (the key field was cleared) deletes the line.
                      {
                        KIRO_API_KEY: env.KIRO_API_KEY,
                        KIRO_TRUST_ALL_TOOLS: env.KIRO_TRUST_ALL_TOOLS,
                      }
                    )
                  }
                />
              ) : selectedAgent.agent_type === "trae" ? (
                <TraeConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  onSave={(env, enabled) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      savedBindingOf(selectedAgent),
                      // The two keys this panel owns, folded into the raw
                      // editor's draft (see the Kiro panel above): the
                      // enable switch and the generic env Save persist that
                      // draft wholesale. `undefined` (a cleared field)
                      // deletes the line.
                      {
                        [TRAE_PAT_ENV]: env[TRAE_PAT_ENV],
                        [TRAE_HOST_ENV]: env[TRAE_HOST_ENV],
                      }
                    )
                  }
                />
              ) : selectedAgent.agent_type === "command_code" ? (
                <CommandCodeConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  onSave={(env, enabled) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      savedBindingOf(selectedAgent),
                      // The key this panel owns, folded into the raw
                      // editor's draft like the TRAE CLI panel's above, so
                      // the enable switch cannot bring back a cleared key.
                      {
                        [COMMAND_CODE_API_KEY_ENV]:
                          env[COMMAND_CODE_API_KEY_ENV],
                      }
                    )
                  }
                />
              ) : selectedAgent.agent_type === "minimax_code" ? (
                <MiniMaxCodeConfigPanel />
              ) : selectedAgent.agent_type === "kimi_code" ? (
                <KimiCodeConfigPanel
                  agent={selectedAgent}
                  onSaved={refreshAgents}
                />
              ) : selectedAgent.agent_type === "pi" ? (
                <PiConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  onSaveEnv={(env, enabled) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      savedBindingOf(selectedAgent)
                    )
                  }
                  onSaved={refreshAgents}
                />
              ) : selectedAgent.agent_type === "cursor" ? (
                <CursorConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  onSaveEnv={(env, enabled) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      savedBindingOf(selectedAgent)
                    )
                  }
                  onSaved={refreshAgents}
                  onAffectedSessions={reportAffectedSessions}
                />
              ) : selectedAgent.agent_type === "deepseek" ? (
                <>
                  <DeepSeekConfigPanel
                    agent={selectedAgent}
                    saving={Boolean(savingEnv[selectedAgent.agent_type])}
                    providers={selectedModelProviders}
                    onSaveEnv={(env, enabled, binding) =>
                      persistEnv(
                        selectedAgent.agent_type,
                        enabled,
                        envMapToText(env),
                        binding,
                        // The keys this panel owns, folded into the raw
                        // editor's draft (which the enable switch persists
                        // wholesale) so the two can never disagree.
                        // `DEEPSEEK_ACP_MODEL` is NOT one of them — the raw
                        // editor owns it, and folding it in would overwrite a
                        // model line being typed there.
                        {
                          DEEPSEEK_API_KEY: env.DEEPSEEK_API_KEY,
                          DEEPSEEK_BASE_URL: env.DEEPSEEK_BASE_URL,
                          DEEPSEEK_ACP_PROVIDER: env.DEEPSEEK_ACP_PROVIDER,
                        }
                      )
                    }
                  />
                </>
              ) : selectedAgent.agent_type === "qoder" ? (
                <QoderConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  onSaveEnv={(env, enabled) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      savedBindingOf(selectedAgent),
                      // The one key this panel owns, folded into the raw
                      // editor's draft. That draft is persisted WHOLESALE by
                      // the page's Save, so without this a saved token would
                      // be silently deleted the moment it runs. `undefined`
                      // (the token field was cleared) deletes the line, which
                      // is the outcome clearing it asks for.
                      {
                        QODER_PERSONAL_ACCESS_TOKEN:
                          env.QODER_PERSONAL_ACCESS_TOKEN,
                      }
                    )
                  }
                  onSaved={refreshAgents}
                  onAffectedSessions={reportAffectedSessions}
                />
              ) : selectedAgent.agent_type === "antigravity" ? (
                <AntigravityConfigPanel
                  agent={selectedAgent}
                  saving={Boolean(savingEnv[selectedAgent.agent_type])}
                  providers={selectedModelProviders}
                  onSaveEnv={(env, enabled, binding) =>
                    persistEnv(
                      selectedAgent.agent_type,
                      enabled,
                      envMapToText(env),
                      binding,
                      // The keys this panel owns, folded into the raw
                      // editor's draft. That draft is persisted WHOLESALE by
                      // the page's Save, so without this a saved auth method
                      // would be silently deleted the moment it runs.
                      // `undefined` (the method does not use that
                      // credential) deletes the line, which is exactly what
                      // switching methods asks for.
                      // The gateway keys only when this save binds or
                      // unbinds: otherwise they are the raw editor's, and
                      // folding the stored ones in would erase a gateway
                      // being typed there.
                      Object.fromEntries(
                        [
                          ...ANTIGRAVITY_ENV_KEYS,
                          ...(binding != null ||
                          selectedAgent.model_provider_id != null
                            ? ANTIGRAVITY_GATEWAY_ENV_KEYS
                            : []),
                        ].map((key) => [key, env[key]])
                      ),
                      // A save moving to another provider may drop the
                      // default model (the old provider's): the draft loses
                      // that line only while it still holds the stored
                      // value, checked when the save lands.
                      env.AGY_ACP_DEFAULT_MODEL === undefined &&
                        selectedAgent.env.AGY_ACP_DEFAULT_MODEL !== undefined
                        ? {
                            AGY_ACP_DEFAULT_MODEL:
                              selectedAgent.env.AGY_ACP_DEFAULT_MODEL,
                          }
                        : undefined
                    )
                  }
                  onSaved={refreshAgents}
                />
              ) : selectedAgent.agent_type === "grok" ? (
                <>
                  {/* Authentication — method selector + method-specific body.
                      Mirrors the Cursor panel: an explicit choice between the
                      `grok login` subscription and an XAI_API_KEY, recognized
                      on load via inferGrokMode and recorded as GROK_AUTH_MODE. */}
                  <AgentPanelCard>
                    <div className="space-y-1.5">
                      <label className="text-xs font-medium">
                        {t("grok.authTitle")}
                      </label>
                      <Select
                        value={selectedDraft.grokAuthMode}
                        disabled={grokSaving}
                        onValueChange={(value) =>
                          handleGrokAuthModeChange(value as GrokAuthMethod)
                        }
                      >
                        <SelectTrigger
                          className="w-full"
                          aria-label={t("grok.authMode")}
                        >
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value="subscription">
                            {t("authModeOfficialSubscription")}
                          </SelectItem>
                          <SelectItem value="api_key">
                            {t("grok.authModeApiKey")}
                          </SelectItem>
                          <SelectItem value="custom">
                            {t("grok.authModeCustom")}
                          </SelectItem>
                        </SelectContent>
                      </Select>
                      <p className="text-2xs text-muted-foreground">
                        {selectedDraft.grokAuthMode === "subscription"
                          ? t("grok.subscriptionHint")
                          : selectedDraft.grokAuthMode === "custom"
                            ? t("grok.authModeCustomHint")
                            : t("grok.authModeApiKeyHint")}
                      </p>
                    </div>

                    {selectedDraft.grokAuthMode === "subscription" ? (
                      // Subscription: a copyable `grok login` command. Its
                      // session lives in ~/.grok/auth.json (untouched here); the
                      // launch path strips any inherited XAI_API_KEY.
                      <div className="space-y-1.5">
                        <p className="text-2xs text-muted-foreground">
                          {t("grok.loginHint")}
                        </p>
                        <div className="flex items-center gap-2">
                          <code className="flex-1 overflow-x-auto rounded bg-muted px-2 py-1 text-2xs font-mono whitespace-nowrap">
                            {GROK_LOGIN_COMMAND}
                          </code>
                          <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            className="h-7 w-7 shrink-0 p-0"
                            onClick={async () => {
                              const ok =
                                await copyTextToClipboard(GROK_LOGIN_COMMAND)
                              if (ok) toast.success(t("grok.commandCopied"))
                            }}
                            title={t("grok.copyCommand")}
                            aria-label={t("grok.copyCommand")}
                          >
                            <Copy className="h-3 w-3" />
                          </Button>
                        </div>
                      </div>
                    ) : selectedDraft.grokAuthMode === "api_key" ? (
                      // API key: the non-interactive XAI_API_KEY credential.
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          XAI_API_KEY
                        </label>
                        <div className="flex items-center gap-2">
                          <Input
                            type={
                              showApiKeys[selectedAgent.agent_type]
                                ? "text"
                                : "password"
                            }
                            value={selectedDraft.apiKey}
                            onChange={(event) =>
                              handleImportantConfigChange(
                                "apiKey",
                                event.target.value
                              )
                            }
                            placeholder="xai-..."
                            aria-label="XAI_API_KEY"
                            name="grok-xai-api-key"
                            autoComplete="off"
                            spellCheck={false}
                            disabled={grokSaving}
                          />
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={grokSaving}
                            onClick={() =>
                              setShowApiKeys((prev) => ({
                                ...prev,
                                [selectedAgent.agent_type]:
                                  !prev[selectedAgent.agent_type],
                              }))
                            }
                            aria-label={
                              showApiKeys[selectedAgent.agent_type]
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                            title={
                              showApiKeys[selectedAgent.agent_type]
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                          >
                            {showApiKeys[selectedAgent.agent_type] ? (
                              <EyeOff className="h-3.5 w-3.5" />
                            ) : (
                              <Eye className="h-3.5 w-3.5" />
                            )}
                          </Button>
                        </div>
                        <p className="text-2xs text-muted-foreground">
                          {selectedDraft.apiKey.trim()
                            ? t("grok.authKeyConfigured")
                            : t("grok.authKeyMissing")}
                        </p>
                      </div>
                    ) : null}
                  </AgentPanelCard>

                  {/* Custom model (BYO endpoint) → [model.<id>] + [models].default.
                      Only shown (and saved) in the `custom` auth method: a model
                      id registers a custom Grok model as the default; the other
                      methods omit the codeg-managed block. */}
                  {selectedDraft.grokAuthMode === "custom" ? (
                    <AgentPanelCard
                      title={t("grok.customModelTitle")}
                      description={t("grok.customModelHint")}
                    >
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("grok.customModelIdLabel")}
                        </label>
                        <ModelIdInputWithFetch
                          value={selectedDraft.grokCustomModelId}
                          onChange={(value) =>
                            updateSelectedDraft((current) => ({
                              ...current,
                              grokCustomModelId: value,
                            }))
                          }
                          state={grokProviderModels}
                          placeholder={t("grok.customModelIdPlaceholder")}
                          aria-label={t("grok.customModelIdLabel")}
                          disabled={grokSaving}
                        />
                        <p className="text-2xs text-muted-foreground">
                          {t("grok.customModelIdHint")}
                        </p>
                      </div>

                      <div className="grid gap-3 md:grid-cols-2">
                        <div className="space-y-1.5">
                          <label className="text-2xs text-muted-foreground">
                            {t("grok.customBaseUrlLabel")}
                          </label>
                          <Input
                            value={selectedDraft.grokCustomBaseUrl}
                            onChange={(event) =>
                              updateSelectedDraft((current) => ({
                                ...current,
                                grokCustomBaseUrl: event.target.value,
                              }))
                            }
                            placeholder={t("grok.customBaseUrlPlaceholder")}
                            aria-label={t("grok.customBaseUrlLabel")}
                            autoComplete="off"
                            spellCheck={false}
                            disabled={grokSaving}
                          />
                        </div>
                        <div className="space-y-1.5">
                          <label className="text-2xs text-muted-foreground">
                            {t("grok.customApiBackendLabel")}
                          </label>
                          <Select
                            value={
                              selectedDraft.grokCustomApiBackend ||
                              GROK_DEFAULT_API_BACKEND
                            }
                            disabled={grokSaving}
                            onValueChange={(value) =>
                              updateSelectedDraft((current) => ({
                                ...current,
                                grokCustomApiBackend: value,
                              }))
                            }
                          >
                            <SelectTrigger
                              className="w-full"
                              aria-label={t("grok.customApiBackendLabel")}
                            >
                              <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                              <SelectItem value="responses">
                                {t("grok.backendResponses")}
                              </SelectItem>
                              <SelectItem value="chat_completions">
                                {t("grok.backendChatCompletions")}
                              </SelectItem>
                              <SelectItem value="messages">
                                {t("grok.backendMessages")}
                              </SelectItem>
                            </SelectContent>
                          </Select>
                        </div>
                      </div>

                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("grok.customApiKeyLabel")}
                        </label>
                        <div className="flex items-center gap-2">
                          <Input
                            type={showGrokCustomKey ? "text" : "password"}
                            value={selectedDraft.grokCustomApiKey}
                            onChange={(event) =>
                              updateSelectedDraft((current) => ({
                                ...current,
                                grokCustomApiKey: event.target.value,
                              }))
                            }
                            placeholder="xai-..."
                            aria-label={t("grok.customApiKeyLabel")}
                            name="grok-custom-api-key"
                            autoComplete="off"
                            spellCheck={false}
                            disabled={grokSaving}
                          />
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={grokSaving}
                            onClick={() =>
                              setShowGrokCustomKey((prev) => !prev)
                            }
                            aria-label={
                              showGrokCustomKey
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                            title={
                              showGrokCustomKey
                                ? t("actions.hideApiKey")
                                : t("actions.showApiKey")
                            }
                          >
                            {showGrokCustomKey ? (
                              <EyeOff className="h-3.5 w-3.5" />
                            ) : (
                              <Eye className="h-3.5 w-3.5" />
                            )}
                          </Button>
                        </div>
                        <p className="text-2xs text-muted-foreground">
                          {t("grok.customApiKeyHint")}
                        </p>
                      </div>

                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("grok.customContextWindowLabel")}
                        </label>
                        <Input
                          type="number"
                          inputMode="numeric"
                          value={selectedDraft.grokCustomContextWindow}
                          onChange={(event) =>
                            updateSelectedDraft((current) => ({
                              ...current,
                              grokCustomContextWindow: event.target.value,
                            }))
                          }
                          placeholder="500000"
                          aria-label={t("grok.customContextWindowLabel")}
                          disabled={grokSaving}
                        />
                        <p className="text-2xs text-muted-foreground">
                          {t("grok.customContextWindowHint")}
                        </p>
                      </div>

                      <ModelIdListField
                        ids={selectedDraft.grokCustomExtraModels}
                        onChange={(ids) =>
                          updateSelectedDraft((current) => ({
                            ...current,
                            grokCustomExtraModels: ids,
                          }))
                        }
                        state={grokProviderModels}
                        readOnly={grokSaving}
                        title={tModels("grokList.title")}
                        hint={tModels("grokList.hint")}
                      />

                      {/* [model.<id>].reasoning_efforts — without levels from
                          here or from Grok's own model catalog (it never asks
                          the custom base_url), Grok reports no effort support
                          and the composer has no effort selector for this
                          model. */}
                      <div className="space-y-1.5">
                        <label
                          id="grok-custom-reasoning-efforts-label"
                          className="text-2xs text-muted-foreground"
                        >
                          {t("grok.customReasoningEffortsLabel")}
                        </label>
                        <div
                          role="group"
                          aria-labelledby="grok-custom-reasoning-efforts-label"
                          className="flex flex-wrap gap-1.5"
                        >
                          {grokReasoningEffortChoices(
                            selectedDraft.grokCustomReasoningEfforts
                          ).map((level) => {
                            const active =
                              selectedDraft.grokCustomReasoningEfforts.includes(
                                level
                              )
                            return (
                              <button
                                key={level}
                                type="button"
                                disabled={grokSaving}
                                onClick={() =>
                                  updateSelectedDraft((current) => ({
                                    ...current,
                                    grokCustomReasoningEfforts:
                                      toggleGrokReasoningEffort(
                                        current.grokCustomReasoningEfforts,
                                        level
                                      ),
                                  }))
                                }
                                aria-pressed={active}
                                className={cn(
                                  "rounded-4xl border px-2 py-0.5 font-mono text-2xs transition-colors",
                                  active
                                    ? "border-primary/40 bg-primary/10 text-foreground"
                                    : "border-border text-muted-foreground hover:bg-muted"
                                )}
                              >
                                {level}
                              </button>
                            )
                          })}
                        </div>
                        <p className="text-2xs text-muted-foreground">
                          {selectedDraft.grokCustomReasoningEfforts.length === 0
                            ? t("grok.customReasoningEffortsEmptyHint")
                            : t("grok.customReasoningEffortsHint")}
                        </p>
                      </div>
                    </AgentPanelCard>
                  ) : null}
                </>
              ) : usesGenericEditor(selectedAgent.agent_type) ? (
                <>
                  {/* Only framed when it can hold something: a generic agent
                      without URL/key env fields would otherwise get an empty
                      card. */}
                  {(selectedAgent.agent_type === "claude_code" ||
                    importantFieldsFor(selectedAgent.agent_type).apiBaseUrl ||
                    importantFieldsFor(selectedAgent.agent_type).apiKey) && (
                    <AgentPanelCard>
                      {selectedAgent.agent_type === "claude_code" && (
                        <div className="space-y-1.5">
                          <label className="text-2xs text-muted-foreground">
                            {t("claude.authMode")}
                          </label>
                          <Select
                            value={selectedDraft.claudeAuthMode}
                            onValueChange={(value) => {
                              if (
                                CLAUDE_AUTH_MODES.includes(
                                  value as ClaudeAuthMode
                                )
                              ) {
                                handleClaudeAuthModeChange(
                                  value as ClaudeAuthMode
                                )
                              }
                            }}
                          >
                            <SelectTrigger className="w-full">
                              <SelectValue />
                            </SelectTrigger>
                            <SelectContent align="start">
                              <SelectItem value="official_subscription">
                                {t("authModeOfficialSubscription")}
                              </SelectItem>
                              <SelectItem value="custom">
                                {t("authModeCustomEndpoint")}
                              </SelectItem>
                              <SelectItem value="model_provider">
                                {t("authModeModelProvider")}
                              </SelectItem>
                            </SelectContent>
                          </Select>
                          <p className="text-2xs text-muted-foreground">
                            {selectedDraft.claudeAuthMode ===
                            "official_subscription"
                              ? t("claude.officialSubscriptionHint")
                              : selectedDraft.claudeAuthMode === "custom"
                                ? t("authModeCustomEndpointHint")
                                : t("modelProviderHint")}
                          </p>
                        </div>
                      )}

                      {selectedAgent.agent_type === "claude_code" &&
                        selectedDraft.claudeAuthMode === "model_provider" && (
                          <ProviderBindingSelect
                            value={selectedDraft.modelProviderId}
                            providers={selectedModelProviders}
                            onChange={handleModelProviderSelect}
                          />
                        )}

                      {(selectedAgent.agent_type !== "claude_code" ||
                        selectedDraft.claudeAuthMode === "custom" ||
                        selectedDraft.claudeAuthMode === "model_provider") && (
                        <>
                          {importantFieldsFor(selectedAgent.agent_type)
                            .apiBaseUrl && (
                            <div className="space-y-1.5">
                              <label className="text-2xs text-muted-foreground">
                                API URL
                              </label>
                              <Input
                                value={selectedDraft.apiBaseUrl}
                                readOnly={
                                  selectedAgent.agent_type === "claude_code" &&
                                  selectedDraft.claudeAuthMode ===
                                    "model_provider"
                                }
                                onChange={(event) => {
                                  handleImportantConfigChange(
                                    "apiBaseUrl",
                                    event.target.value
                                  )
                                }}
                                placeholder="https://api.example.com"
                              />
                            </div>
                          )}

                          {importantFieldsFor(selectedAgent.agent_type)
                            .apiKey && (
                            <div className="space-y-1.5">
                              <label className="text-2xs text-muted-foreground">
                                API Key
                              </label>
                              <div className="flex items-center gap-2">
                                <Input
                                  type={
                                    showApiKeys[selectedAgent.agent_type]
                                      ? "text"
                                      : "password"
                                  }
                                  value={selectedDraft.apiKey}
                                  readOnly={
                                    selectedAgent.agent_type ===
                                      "claude_code" &&
                                    selectedDraft.claudeAuthMode ===
                                      "model_provider"
                                  }
                                  onChange={(event) => {
                                    handleImportantConfigChange(
                                      "apiKey",
                                      event.target.value
                                    )
                                  }}
                                  placeholder="sk-..."
                                />
                                <Button
                                  type="button"
                                  variant="outline"
                                  size="sm"
                                  onClick={() => {
                                    setShowApiKeys((prev) => ({
                                      ...prev,
                                      [selectedAgent.agent_type]:
                                        !prev[selectedAgent.agent_type],
                                    }))
                                  }}
                                  title={
                                    showApiKeys[selectedAgent.agent_type]
                                      ? t("actions.hideApiKey")
                                      : t("actions.showApiKey")
                                  }
                                  aria-label={
                                    showApiKeys[selectedAgent.agent_type]
                                      ? t("actions.hideApiKey")
                                      : t("actions.showApiKey")
                                  }
                                >
                                  {showApiKeys[selectedAgent.agent_type] ? (
                                    <EyeOff className="h-3.5 w-3.5" />
                                  ) : (
                                    <Eye className="h-3.5 w-3.5" />
                                  )}
                                </Button>
                              </div>
                            </div>
                          )}
                        </>
                      )}
                    </AgentPanelCard>
                  )}
                  {selectedAgent.agent_type === "claude_code" &&
                    selectedDraft.claudeAuthMode !==
                      "official_subscription" && (
                      <AgentPanelCard
                        title={t("claude.gatewayDiscovery")}
                        description={t("claude.gatewayDiscoveryHint")}
                        htmlFor="claude-gateway-discovery"
                        control={
                          <Switch
                            id="claude-gateway-discovery"
                            checked={selectedDraft.claudeGatewayDiscovery}
                            onCheckedChange={handleClaudeGatewayDiscoveryChange}
                            aria-label={t("claude.gatewayDiscoveryAria")}
                          />
                        }
                      />
                    )}
                </>
              ) : null}
            </AgentProviderSection>
          ),
          defaults: (
            <AgentDefaultsSection>
              {selectedAgent.agent_type === "codex" ? (
                <>
                  {(selectedDraft.codexAuthMode === "api_key" ||
                    selectedDraft.codexAuthMode === "model_provider") && (
                    <div className="space-y-1.5">
                      <CodexModelListEditor
                        value={selectedDraft.codexModelList}
                        onChange={handleCodexModelListChange}
                        endpoint={codexCatalogEndpoint}
                      />
                      {selectedDraft.codexAuthMode === "api_key" && (
                        <CodexSavePreview
                          configToml={selectedDraft.codexConfigTomlText}
                          authJson={selectedDraft.codexAuthJsonText}
                          modelList={
                            serializeCodexModelConfig(
                              selectedDraft.codexModelList
                            ) ?? ""
                          }
                        />
                      )}
                    </div>
                  )}

                  {/* ---- Sandbox & approvals (config.toml thread defaults) ----
                      A session's mode, once picked in the composer, carries its
                      own policy and wins over these keys. */}
                  <AgentPanelCard
                    title={t("codex.sandboxGroupTitle")}
                    description={t("codex.sandboxGroupHint")}
                  >
                    {selectedDraft.codexSandboxShadowed ? (
                      <p className="text-2xs text-yellow-500">
                        {t("codex.sandboxShadowedWarning")}
                      </p>
                    ) : null}
                    {selectedDraft.codexSandboxHasPermissionsTable &&
                    !selectedDraft.codexSandboxShadowed ? (
                      <p className="text-2xs text-yellow-500">
                        {t("codex.sandboxPermissionsTableWarning")}
                      </p>
                    ) : null}

                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {t("codex.approvalPolicyLabel")}
                      </label>
                      <Select
                        value={
                          selectedDraft.codexApprovalPolicy ||
                          CODEX_SANDBOX_UNSET_OPTION
                        }
                        onValueChange={(value) => {
                          updateSelectedDraft((current) => ({
                            ...current,
                            codexApprovalPolicy:
                              value === CODEX_SANDBOX_UNSET_OPTION
                                ? CODEX_SANDBOX_UNSET
                                : (value as CodexApprovalPolicyChoice),
                          }))
                        }}
                      >
                        <SelectTrigger className="h-8 text-xs">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent align="start">
                          <SelectItem value={CODEX_SANDBOX_UNSET_OPTION}>
                            {t("codex.approvalPolicyUnset")}
                          </SelectItem>
                          {CODEX_APPROVAL_POLICY_VALUES.map((value) => (
                            <SelectItem key={value} value={value}>
                              {t(`codex.approvalPolicy_${value}`)}
                            </SelectItem>
                          ))}
                          {/* Listed only so the trigger can name the value
                              config.toml holds; it cannot be picked. */}
                          {selectedDraft.codexApprovalPolicy ===
                          CODEX_RETIRED_APPROVAL_POLICY ? (
                            <SelectItem
                              value={CODEX_RETIRED_APPROVAL_POLICY}
                              disabled
                            >
                              {t("codex.approvalPolicy_untrusted")}
                            </SelectItem>
                          ) : null}
                        </SelectContent>
                      </Select>
                      {/* codex refuses to load a config carrying
                          `untrusted`, so with it in config.toml no Codex
                          session starts, here or in the Codex CLI. */}
                      {selectedDraft.codexApprovalPolicy ===
                      CODEX_RETIRED_APPROVAL_POLICY ? (
                        <p className="text-2xs text-destructive">
                          {t("codex.approvalPolicyUntrustedRetired")}
                        </p>
                      ) : null}
                    </div>

                    {selectedDraft.codexApprovalPolicy === "granular" ? (
                      <div className="space-y-1 border-t pt-3">
                        <p className="text-2xs text-muted-foreground">
                          {t("codex.granularHint")}
                        </p>
                        {CODEX_GRANULAR_KEYS.map((key) => (
                          <div
                            className="flex items-center justify-between gap-2 py-0.5"
                            key={key}
                          >
                            <label className="text-2xs text-muted-foreground">
                              {t(`codex.granular_${key}`)}
                            </label>
                            <Switch
                              checked={selectedDraft.codexGranular[key]}
                              onCheckedChange={(checked) => {
                                updateSelectedDraft((current) => ({
                                  ...current,
                                  codexGranular: {
                                    ...current.codexGranular,
                                    [key]: checked,
                                  },
                                }))
                              }}
                              aria-label={t(`codex.granular_${key}`)}
                            />
                          </div>
                        ))}
                      </div>
                    ) : null}

                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {t("codex.sandboxModeLabel")}
                      </label>
                      <Select
                        disabled={selectedDraft.codexSandboxShadowed}
                        value={
                          selectedDraft.codexSandboxMode ||
                          CODEX_SANDBOX_UNSET_OPTION
                        }
                        onValueChange={(value) => {
                          updateSelectedDraft((current) => ({
                            ...current,
                            codexSandboxMode:
                              value === CODEX_SANDBOX_UNSET_OPTION
                                ? CODEX_SANDBOX_UNSET
                                : (value as CodexSandboxModeChoice),
                          }))
                        }}
                      >
                        <SelectTrigger className="h-8 text-xs">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent align="start">
                          <SelectItem value={CODEX_SANDBOX_UNSET_OPTION}>
                            {t("codex.sandboxModeUnset")}
                          </SelectItem>
                          {CODEX_SANDBOX_MODE_VALUES.map((value) => (
                            <SelectItem key={value} value={value}>
                              {t(`codex.sandboxMode_${value}`)}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                      <p className="text-2xs text-muted-foreground">
                        {t("codex.sandboxModeHint")}
                      </p>
                      {/* Sandbox mode is also the mode a session starts in
                          (#442), so it reaches ordinary prompts too. Worth
                          stating next to the control that does it. */}
                      {codexSandboxSeedsMode(
                        selectedDraft.codexSandboxShadowed
                      ) ? (
                        <p className="text-2xs text-muted-foreground">
                          {t("codex.sandboxModeSeedsPresetHint")}
                        </p>
                      ) : null}
                    </div>

                    {codexWorkspaceWriteApplies(
                      selectedDraft.codexSandboxMode
                    ) && !selectedDraft.codexSandboxShadowed ? (
                      <div className="space-y-2 border-t pt-3">
                        <div className="space-y-1">
                          <label className="text-2xs text-muted-foreground">
                            {t("codex.writableRootsLabel")}
                          </label>
                          <Textarea
                            className="min-h-16 font-mono text-2xs"
                            spellCheck={false}
                            value={selectedDraft.codexWritableRootsText}
                            onChange={(event) => {
                              const next = event.target.value
                              updateSelectedDraft((current) => ({
                                ...current,
                                codexWritableRootsText: next,
                              }))
                            }}
                            placeholder={"/Users/me/shared\n/srv/cache"}
                          />
                          {codexRelativeWritableRoot ? (
                            <p className="text-2xs text-red-500">
                              {t("codex.sandboxRootsRelativeError", {
                                path: codexRelativeWritableRoot,
                              })}
                            </p>
                          ) : (
                            <p className="text-2xs text-muted-foreground">
                              {t("codex.writableRootsHint")}
                            </p>
                          )}
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <label className="text-2xs text-muted-foreground">
                            {t("codex.networkAccessLabel")}
                          </label>
                          <Switch
                            checked={selectedDraft.codexNetworkAccess}
                            onCheckedChange={(checked) => {
                              updateSelectedDraft((current) => ({
                                ...current,
                                codexNetworkAccess: checked,
                              }))
                            }}
                            aria-label={t("codex.networkAccessLabel")}
                          />
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <label className="text-2xs text-muted-foreground">
                            {t("codex.excludeTmpdirLabel")}
                          </label>
                          <Switch
                            checked={selectedDraft.codexExcludeTmpdirEnvVar}
                            onCheckedChange={(checked) => {
                              updateSelectedDraft((current) => ({
                                ...current,
                                codexExcludeTmpdirEnvVar: checked,
                              }))
                            }}
                            aria-label={t("codex.excludeTmpdirLabel")}
                          />
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <label className="text-2xs text-muted-foreground">
                            {t("codex.excludeSlashTmpLabel")}
                          </label>
                          <Switch
                            checked={selectedDraft.codexExcludeSlashTmp}
                            onCheckedChange={(checked) => {
                              updateSelectedDraft((current) => ({
                                ...current,
                                codexExcludeSlashTmp: checked,
                              }))
                            }}
                            aria-label={t("codex.excludeSlashTmpLabel")}
                          />
                        </div>
                      </div>
                    ) : null}
                  </AgentPanelCard>
                </>
              ) : selectedAgent.agent_type === "gemini" ? (
                <AgentPanelCard>
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      Model
                    </label>
                    <ModelIdInputWithFetch
                      value={selectedDraft.model}
                      onChange={(value) => {
                        handleGeminiFieldChange("model", value)
                      }}
                      state={geminiProviderModels}
                      placeholder="gemini-3-pro-preview"
                    />
                    <p className="text-2xs text-muted-foreground">
                      {t("modelHintDefault")}
                    </p>
                  </div>
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "open_code" ? (
                <>
                  <AgentPanelCard>
                    <div className="grid gap-3 md:grid-cols-2">
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("openCode.mainModel")}
                        </label>
                        <OpenCodeModelCombobox
                          value={selectedOpenCodeConfig?.model ?? ""}
                          onValueChange={(v) =>
                            handleOpenCodeFieldChange("model", v)
                          }
                          groups={openCodeModelOptions}
                          placeholder="provider/model-id"
                        />
                      </div>
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("openCode.smallModel")}
                        </label>
                        <OpenCodeModelCombobox
                          value={selectedOpenCodeConfig?.smallModel ?? ""}
                          onValueChange={(v) =>
                            handleOpenCodeFieldChange("small_model", v)
                          }
                          groups={openCodeModelOptions}
                          placeholder="provider/model-id"
                        />
                      </div>
                    </div>
                  </AgentPanelCard>

                  {/*
                    Same contract as the permissions editor above: it owns a
                    disjoint set of top-level keys, rewrites the whole
                    document, and leaves the write to the page's Save.
                  */}
                  <OpenCodeBehaviorSection
                    configText={selectedDraft.configText}
                    onChange={handleConfigTextChange}
                    disabled={selectedIsSavingConfig}
                  />
                </>
              ) : selectedAgent.agent_type === "cline" ? (
                <AgentPanelCard>
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      Model
                    </label>
                    <ModelIdInputWithFetch
                      value={selectedDraft.clineModel}
                      onChange={(value) => {
                        handleClineFieldChange("clineModel", value)
                      }}
                      state={clineProviderModels}
                      placeholder="claude-sonnet-5-6"
                    />
                  </div>

                  {selectedDraft.clineProvider ===
                    CLINE_CUSTOM_MODEL_PROVIDER && (
                    <ModelIdListField
                      ids={selectedDraft.clineModels ?? []}
                      onChange={(ids) =>
                        handleClineFieldChange("clineModels", ids)
                      }
                      state={clineProviderModels}
                      title={tModels("clineList.title")}
                      hint={tModels("clineList.hint")}
                    />
                  )}
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "hermes" ? (
                <AgentPanelCard>
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      {t("hermes.modelName")}
                    </label>
                    <ModelIdInputWithFetch
                      value={selectedDraft.model}
                      onChange={(value) =>
                        handleHermesFieldChange("model", value)
                      }
                      state={hermesProviderModels}
                      placeholder="moonshotai/kimi-k2"
                      disabled={selectedIsSavingConfig}
                    />
                  </div>
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "deepseek" ? (
                <>
                  {/* What the composer's per-session model picker gets to
                    choose from. Through deepseek-acp 0.9.0 that is an
                    editable catalog in the harness' own `settings.yaml`
                    (`llm-deepseek.models`), not the agent env, so it has its
                    own section and its own save. 0.10.0 and 0.11.0 build
                    that catalog into the bridge and read the file no more;
                    0.12.0 lays the section over it again. From 0.10.0 the
                    bridge also reads `llm-pi-ai.providers` in its own
                    document, where each route adds a provider's catalog to
                    the same picker, so 0.12.0 on shows both editors. Judged
                    on the installed release, else the pinned one. */}
                  {deepseekReadsHarnessCatalog(deepseekVersion) && (
                    <DeepSeekModelListEditor
                      key={deepseekVersion ?? ""}
                      version={deepseekVersion}
                      launchModel={selectedAgent.env.DEEPSEEK_ACP_MODEL}
                      endpoint={
                        // Only the releases before 0.10.0 get the import:
                        // they speak OpenAI Chat Completions to
                        // DEEPSEEK_BASE_URL (else their default endpoint),
                        // which lists models the OpenAI way. From 0.10.0 the
                        // official route speaks Anthropic Messages, and from
                        // 0.12.0 the section may set its own `baseURL`, so
                        // the endpoint the agent really uses (and whose key
                        // this is) cannot be told from the env alone.
                        deepseekReadsProviderRoutes(deepseekVersion)
                          ? undefined
                          : {
                              baseUrl:
                                selectedAgent.env.DEEPSEEK_BASE_URL?.trim() ||
                                DEEPSEEK_LEGACY_BASE_URL,
                              apiKey: selectedAgent.env.DEEPSEEK_API_KEY ?? "",
                            }
                      }
                    />
                  )}
                  {deepseekReadsProviderRoutes(deepseekVersion) && (
                    <DeepSeekProviderRoutesEditor />
                  )}
                </>
              ) : selectedAgent.agent_type === "grok" ? (
                <>
                  {/* Structured controls — mode + reasoning effort */}
                  <AgentPanelCard>
                    <div className="grid gap-3 md:grid-cols-2">
                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("grok.permissionModeLabel")}
                        </label>
                        <Select
                          value={selectedDraft.grokPermissionMode || GROK_UNSET}
                          disabled={grokSaving}
                          onValueChange={(value) =>
                            updateSelectedDraft((current) => ({
                              ...current,
                              grokPermissionMode:
                                value === GROK_UNSET ? "" : value,
                            }))
                          }
                        >
                          <SelectTrigger
                            className="w-full"
                            aria-label={t("grok.permissionModeLabel")}
                          >
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            <SelectItem value={GROK_UNSET}>
                              {t("grok.optionDefault")}
                            </SelectItem>
                            <SelectItem value="default">
                              {t("grok.permissionDefault")}
                            </SelectItem>
                            <SelectItem value="acceptEdits">
                              {t("grok.permissionAcceptEdits")}
                            </SelectItem>
                            <SelectItem value="auto">
                              {t("grok.permissionAuto")}
                            </SelectItem>
                            <SelectItem value="bypassPermissions">
                              {t("grok.permissionAlwaysApprove")}
                            </SelectItem>
                          </SelectContent>
                        </Select>
                      </div>

                      <div className="space-y-1.5">
                        <label className="text-2xs text-muted-foreground">
                          {t("grok.reasoningEffortLabel")}
                        </label>
                        <Select
                          value={
                            selectedDraft.grokReasoningEffort || GROK_UNSET
                          }
                          disabled={grokSaving}
                          onValueChange={(value) =>
                            updateSelectedDraft((current) => ({
                              ...current,
                              grokReasoningEffort:
                                value === GROK_UNSET ? "" : value,
                            }))
                          }
                        >
                          <SelectTrigger
                            className="w-full"
                            aria-label={t("grok.reasoningEffortLabel")}
                          >
                            <SelectValue />
                          </SelectTrigger>
                          <SelectContent>
                            <SelectItem value={GROK_UNSET}>
                              {t("grok.optionDefault")}
                            </SelectItem>
                            <SelectItem value="low">
                              {t("grok.effortLow")}
                            </SelectItem>
                            <SelectItem value="medium">
                              {t("grok.effortMedium")}
                            </SelectItem>
                            <SelectItem value="high">
                              {t("grok.effortHigh")}
                            </SelectItem>
                            <SelectItem value="xhigh">
                              {t("grok.effortXhigh")}
                            </SelectItem>
                          </SelectContent>
                        </Select>
                      </div>
                    </div>
                  </AgentPanelCard>

                  {/* Compaction — session-global auto-compact threshold. */}
                  <AgentPanelCard>
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {t("grok.autoCompactLabel")}
                      </label>
                      <Input
                        type="number"
                        inputMode="numeric"
                        min={0}
                        max={100}
                        value={selectedDraft.grokAutoCompactThreshold}
                        onChange={(event) =>
                          updateSelectedDraft((current) => ({
                            ...current,
                            grokAutoCompactThreshold: event.target.value,
                          }))
                        }
                        placeholder="85"
                        aria-label={t("grok.autoCompactLabel")}
                        disabled={grokSaving}
                      />
                      <p className="text-2xs text-muted-foreground">
                        {t("grok.autoCompactHint")}
                      </p>
                    </div>
                  </AgentPanelCard>
                </>
              ) : selectedAgent.agent_type === "claude_code" ? (
                <>
                  <ClaudeModelDefaults
                    value={selectedDraft}
                    onChange={handleImportantConfigChange}
                    onPickerChange={(ids) =>
                      updateSelectedDraft((current) =>
                        current.claudeAuthMode === "model_provider"
                          ? { ...current, providerPickerModels: ids }
                          : { ...current, claudePickerModels: ids }
                      )
                    }
                    models={claudeProviderModels}
                  />
                  <AgentPanelCard
                    title={t("claude.thinkingSummaries")}
                    description={t("claude.thinkingSummariesHint")}
                    htmlFor="claude-thinking-summaries"
                    control={
                      <Switch
                        id="claude-thinking-summaries"
                        checked={claudeThinkingSummariesEnabled(
                          selectedDraft.envText
                        )}
                        onCheckedChange={(checked) => {
                          updateSelectedDraft((current) => ({
                            ...current,
                            envText: setClaudeThinkingSummaries(
                              current.envText,
                              checked
                            ),
                          }))
                        }}
                        aria-label={t("claude.thinkingSummaries")}
                      />
                    }
                  />
                  <ClaudePromptCacheFields
                    configText={selectedDraft.configText}
                    onChange={handleClaudePromptCacheTtlChange}
                  />
                </>
              ) : usesGenericEditor(selectedAgent.agent_type) &&
                importantFieldsFor(selectedAgent.agent_type).model ? (
                <DefaultModelField
                  value={selectedDraft.model}
                  readOnly={selectedDraft.modelProviderId != null}
                  onChange={(value) =>
                    handleImportantConfigChange("model", value)
                  }
                />
              ) : null}
            </AgentDefaultsSection>
          ),
          instructions: instructionsPath ? (
            <AgentPanelCard
              title={t("systemInstructions.label")}
              description={t("systemInstructions.hint")}
              htmlFor="agent-system-instructions"
            >
              {/* The file name is what tells the user which file
                  this is (CLAUDE.md, GEMINI.md, AGENTS.md …), so a
                  long path gives up its directory, never the name. */}
              <div className="flex items-center gap-1.5 rounded-md border bg-background/60 py-0.5 ps-2 pe-0.5">
                <FileText className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                <span
                  dir="ltr"
                  className="flex min-w-0 flex-1 font-mono text-2xs"
                  title={instructionsPath}
                >
                  {instructionsDir && (
                    <span className="truncate text-muted-foreground">
                      {instructionsDir}
                    </span>
                  )}
                  <span className="shrink-0 text-foreground">
                    {instructionsFile}
                  </span>
                </span>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 w-6 shrink-0 p-0"
                  title={t("systemInstructions.copyPath")}
                  aria-label={t("systemInstructions.copyPath")}
                  onClick={async () => {
                    const ok = await copyTextToClipboard(instructionsPath)
                    if (ok) {
                      toast.success(t("systemInstructions.pathCopied"))
                    }
                  }}
                >
                  <Copy className="h-3 w-3" />
                </Button>
              </div>
              <Textarea
                id="agent-system-instructions"
                value={selectedDraft.systemInstructionsText}
                onChange={(event) => {
                  updateSelectedDraft((current) => ({
                    ...current,
                    systemInstructionsText: event.target.value,
                  }))
                }}
                placeholder={t("systemInstructions.placeholder")}
                className="min-h-40 max-h-[28rem] overflow-y-auto rounded-md bg-background/60 font-mono text-xs leading-relaxed md:text-xs"
                spellCheck={false}
                disabled={selectedIsSavingInstructions}
              />
            </AgentPanelCard>
          ) : null,
          tools: (
            <>
              {/*
                Backed by the same `envText` draft as the env editor (in
                Advanced), not self-persisting: saving on toggle would also
                commit whatever unsaved edits the editor happens to hold.
                The page's one Save owns both.
              */}
              <AgentPanelCard
                title={t("hostTools.label")}
                description={
                  // Codeg's own agents never hand their files and commands
                  // over; there the switch only withholds Codeg's tools.
                  selectedAgent.distribution_type === "native"
                    ? t("hostTools.nativeDescription", {
                        agent: selectedAgent.name,
                      })
                    : t("hostTools.description")
                }
                htmlFor="host-tools-agent-mode"
                control={
                  <Switch
                    id="host-tools-agent-mode"
                    checked={hostToolsAgentModeEnabled(selectedDraft.envText)}
                    onCheckedChange={(checked) => {
                      updateSelectedDraft((current) => ({
                        ...current,
                        envText: setHostToolsAgentMode(
                          current.envText,
                          checked
                        ),
                      }))
                    }}
                    disabled={selectedGrokSaving}
                    aria-label={t("hostTools.label")}
                  />
                }
              />
              {selectedAgent.agent_type === "codex" ? (
                <>
                  {/* `[features].default_mode_request_user_input` — without
                      it codex refuses its own `request_user_input` tool
                      outside Plan mode, so codeg's question cards never
                      appear in an ordinary turn (openai/codex#24750). */}
                  <AgentPanelCard
                    title={t("codex.enableDefaultModeRequestUserInput")}
                    description={t(
                      "codex.enableDefaultModeRequestUserInputHint"
                    )}
                    htmlFor="codex-default-mode-request-user-input"
                    control={
                      <Switch
                        id="codex-default-mode-request-user-input"
                        checked={selectedDraft.codexDefaultModeRequestUserInput}
                        onCheckedChange={
                          handleCodexDefaultModeRequestUserInputChange
                        }
                        aria-label={t(
                          "codex.enableDefaultModeRequestUserInputAria"
                        )}
                      />
                    }
                  />
                </>
              ) : selectedAgent.agent_type === "open_code" ? (
                <>
                  {/*
                    The editor owns the `permission` key and hands back a
                    whole rewritten document, so it goes through the same
                    path as the raw JSON box in Advanced — draft-only, like
                    the model fields, with the page's Save doing the write
                    to opencode.json.
                  */}
                  <OpenCodePermissionsSection
                    configText={selectedDraft.configText}
                    onChange={handleConfigTextChange}
                    disabled={selectedIsSavingConfig}
                  />
                </>
              ) : isCustomAgentType(selectedAgent.agent_type) ? (
                <>
                  <CustomAgentSkillsToggle
                    registryId={customAgentId(selectedAgent.agent_type) ?? ""}
                  />
                  <CustomAgentMcpToggle
                    registryId={customAgentId(selectedAgent.agent_type) ?? ""}
                  />
                </>
              ) : null}
            </>
          ),
          trust: <AgentTrustSection kind={selectedAgent.agent_type} />,
          advanced: (
            <>
              <AgentPanelGroup
                title={t("envVars")}
                description={
                  selectedAgent.agent_type === "zcode"
                    ? t("zcode.runtimeHint")
                    : undefined
                }
              >
                <AgentPanelCard>
                  <div className="relative group">
                    <Textarea
                      value={selectedDraft.envText}
                      onChange={(event) => {
                        updateSelectedDraft((current) => ({
                          ...current,
                          envText: event.target.value,
                        }))
                      }}
                      placeholder={"KEY1=VALUE1\nKEY2=VALUE2"}
                      className="min-h-24"
                      disabled={selectedGrokSaving}
                    />
                    <div className="pointer-events-none absolute inset-0 rounded-md bg-background/10 backdrop-blur-[3px] transition-opacity duration-200 group-focus-within:opacity-0" />
                  </div>
                </AgentPanelCard>
              </AgentPanelGroup>
              {selectedAgent.agent_type === "codex" ? (
                <>
                  {/* Root `suppress_unstable_features_warning` — silences
                      the "Under-development features enabled" notice codex
                      prints on every connect while a flag like
                      request_user_input (MCP & tools) is on. */}
                  <AgentPanelCard
                    title={t("codex.suppressUnstableFeaturesWarning")}
                    description={t("codex.suppressUnstableFeaturesWarningHint")}
                    htmlFor="codex-suppress-unstable-features-warning"
                    control={
                      <Switch
                        id="codex-suppress-unstable-features-warning"
                        checked={
                          selectedDraft.codexSuppressUnstableFeaturesWarning
                        }
                        onCheckedChange={
                          handleCodexSuppressUnstableFeaturesWarningChange
                        }
                        aria-label={t(
                          "codex.suppressUnstableFeaturesWarningAria"
                        )}
                      />
                    }
                  />

                  <AgentPanelCard>
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {t("codex.configTomlNative")}
                      </label>
                      <Textarea
                        value={selectedDraft.codexConfigTomlText}
                        onChange={(event) => {
                          handleCodexConfigTomlTextChange(event.target.value)
                        }}
                        placeholder={`model = "gpt-6.3-astra"
model_reasoning_effort = "high"
model_provider = "codeg"

[model_providers.codeg]
base_url = "https://api.openai.com/v1"`}
                        className="min-h-40 max-h-80 font-mono text-xs"
                      />
                      {selectedDraft.codexAuthMode !== "chatgpt_subscription" &&
                        codexListIsManaged(selectedDraft.codexModelList) && (
                          <p className="text-2xs text-muted-foreground">
                            {t("codex.managedKeysHint")}
                          </p>
                        )}
                    </div>
                  </AgentPanelCard>
                </>
              ) : selectedAgent.agent_type === "open_code" ? (
                <AgentPanelCard>
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      {t("openCode.nativeJsonConfig")}
                    </label>
                    <Textarea
                      value={selectedDraft.configText}
                      onChange={(event) => {
                        handleConfigTextChange(event.target.value)
                      }}
                      placeholder={`{
  "$schema": "https://opencode.ai/config.json",
  "model": "google/gemini-3-pro-preview",
  "provider": {
    "google": {
      "options": {
        "baseURL": "https://generativelanguage.googleapis.com/v1beta"
      }
    }
  }
}`}
                      className="min-h-44 max-h-96 overflow-y-auto font-mono text-xs"
                    />
                    {selectedConfigError && (
                      <div className="rounded-md border border-red-500/30 bg-red-500/5 px-2.5 py-1.5 text-2xs text-red-400">
                        {selectedConfigError}
                      </div>
                    )}
                  </div>
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "cline" ? (
                <AgentPanelCard>
                  <div className="space-y-1.5">
                    <label className="text-2xs text-muted-foreground">
                      {t("nativeJsonConfig")} (config)
                    </label>
                    <Textarea
                      value={selectedDraft.configText}
                      onChange={(event) => {
                        handleConfigTextChange(event.target.value)
                      }}
                      className="min-h-24 font-mono text-xs"
                      placeholder={`{
  "apiProvider": "anthropic",
  "apiKey": "sk-...",
  "model": "claude-sonnet-5-6"
}`}
                    />
                    {selectedConfigError && (
                      <div className="rounded-md border border-red-500/30 bg-red-500/5 px-2.5 py-1.5 text-2xs text-red-400">
                        {selectedConfigError}
                      </div>
                    )}
                  </div>
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "hermes" ? (
                <AgentPanelCard
                  title={t("hermes.advancedTitle")}
                  description={t("hermes.rawConfigHint")}
                >
                  <Textarea
                    value={selectedDraft.hermesConfigYaml}
                    onChange={(event) =>
                      handleHermesFieldChange(
                        "hermesConfigYaml",
                        event.target.value
                      )
                    }
                    placeholder={`model:\n  provider: openrouter\n  default: moonshotai/kimi-k2`}
                    className="min-h-40 max-h-80 font-mono text-xs"
                    disabled={selectedIsSavingConfig}
                  />
                </AgentPanelCard>
              ) : selectedAgent.agent_type === "grok" ? (
                <>
                  {/* Advanced escape hatch — config.toml keys other than the
                      structured controls. Saved together with them by the
                      page's Save (the structured settings merge onto this
                      text, format-preservingly, when it was edited). */}
                  <AgentPanelCard>
                    <Collapsible
                      open={grokAdvancedOpen}
                      onOpenChange={setGrokAdvancedOpen}
                    >
                      <CollapsibleTrigger asChild>
                        <Button
                          variant="ghost"
                          size="sm"
                          className="h-7 gap-1 px-1 text-2xs text-muted-foreground"
                        >
                          <ChevronRight
                            className={cn(
                              "h-3.5 w-3.5 transition-transform",
                              grokAdvancedOpen && "rotate-90"
                            )}
                          />
                          {t("grok.advancedToggle")}
                        </Button>
                      </CollapsibleTrigger>
                      <CollapsibleContent className="space-y-1.5 pt-2">
                        <label className="text-2xs text-muted-foreground">
                          {t("grok.configTomlNative")}
                        </label>
                        <Textarea
                          value={selectedDraft.grokConfigTomlText}
                          onChange={(event) => {
                            const nextText = event.target.value
                            updateSelectedDraft((current) => ({
                              ...current,
                              grokConfigTomlText: nextText,
                            }))
                          }}
                          placeholder={t("grok.configTomlPlaceholder")}
                          className="min-h-40 max-h-80 font-mono text-xs"
                          spellCheck={false}
                          aria-label={t("grok.configTomlNative")}
                          disabled={grokSaving}
                        />
                        <p className="text-2xs text-muted-foreground">
                          {t("grok.configTomlHint")}
                        </p>
                      </CollapsibleContent>
                    </Collapsible>
                  </AgentPanelCard>
                </>
              ) : isCustomAgentType(selectedAgent.agent_type) ? (
                <>
                  {/* The one destructive action keeps its own tinting — the
                      card shape is shared, the color is the warning. */}
                  <AgentPanelCard
                    className="border-destructive/30 bg-destructive/5"
                    icon={Trash2}
                    title={
                      <span className="text-destructive">
                        {t("customAgentRemove")}
                      </span>
                    }
                    description={t("customAgentRemoveHint")}
                    control={
                      <Button
                        variant="outline"
                        size="sm"
                        className="text-destructive hover:text-destructive"
                        disabled={removingCustomAgent}
                        onClick={() => setRemoveConfirmAgent(selectedAgent)}
                      >
                        {removingCustomAgent ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <Trash2 className="h-3.5 w-3.5" />
                        )}
                        {t("customAgentRemove")}
                      </Button>
                    }
                  />
                </>
              ) : usesGenericEditor(selectedAgent.agent_type) ? (
                <>
                  {selectedAgent.agent_type === "claude_code" && (
                    <>
                      <AgentPanelCard
                        title={t("claude.sendAttributionHeader")}
                        htmlFor="claude-send-attribution-header"
                        control={
                          <Switch
                            id="claude-send-attribution-header"
                            checked={selectedDraft.claudeSendAttributionHeader}
                            onCheckedChange={(checked) => {
                              handleClaudeEnvFlagChange(
                                "claudeSendAttributionHeader",
                                CLAUDE_ATTRIBUTION_HEADER_ENV_KEY,
                                checked
                              )
                            }}
                            aria-label={t("claude.sendAttributionHeaderAria")}
                          />
                        }
                      />
                      <AgentPanelCard
                        title={t("claude.disableNonessentialTraffic")}
                        htmlFor="claude-disable-nonessential-traffic"
                        control={
                          <Switch
                            id="claude-disable-nonessential-traffic"
                            checked={
                              selectedDraft.claudeDisableNonessentialTraffic
                            }
                            onCheckedChange={(checked) => {
                              handleClaudeEnvFlagChange(
                                "claudeDisableNonessentialTraffic",
                                CLAUDE_NONESSENTIAL_TRAFFIC_ENV_KEY,
                                checked
                              )
                            }}
                            aria-label={t(
                              "claude.disableNonessentialTrafficAria"
                            )}
                          />
                        }
                      />
                    </>
                  )}
                  <AgentPanelCard>
                    <div className="space-y-1.5">
                      <label className="text-2xs text-muted-foreground">
                        {t("nativeJsonConfig")}
                      </label>
                      <Textarea
                        value={selectedDraft.configText}
                        onChange={(event) => {
                          handleConfigTextChange(event.target.value)
                        }}
                        placeholder={`{
  "apiBaseUrl": "https://api.example.com",
  "apiKey": "sk-...",
  "model": "gpt-6.3-astra",
  "env": {
    "CUSTOM_KEY": "VALUE"
  }
}`}
                        className="min-h-36 font-mono text-xs"
                      />
                      {selectedConfigError && (
                        <div className="rounded-md border border-red-500/30 bg-red-500/5 px-2.5 py-1.5 text-2xs text-red-400">
                          {selectedConfigError}
                        </div>
                      )}
                    </div>
                  </AgentPanelCard>
                </>
              ) : null}
            </>
          ),
        }
      : {}

  // The fix dialogs sit beside the layout, not in it: a layout shows only a
  // spinner while the list reloads, and an install that is running keeps
  // its dialog and its progress through that.
  return (
    <>
      <AgentSettingsLayout
        render={renderLayout}
        parts={{
          loading: loadingAgents,
          toolbar: (
            <div className="flex items-center justify-between gap-3 pb-4">
              <div>
                <h2 className="text-base font-semibold">{t("title")}</h2>
                <p className="text-xs text-muted-foreground mt-1">
                  {t("description")}
                </p>
              </div>
              <div className="flex shrink-0 items-center gap-2">
                {/* The guided setup, on the welcome page; the phone UI has
                    no onboarding. */}
                {!mobileUi && (
                  <Button
                    variant="outline"
                    size="sm"
                    className="h-8 text-xs"
                    onClick={() => {
                      openWelcomePage({ section: "agents" }).catch((err) =>
                        toast.error(toErrorMessage(err))
                      )
                    }}
                  >
                    <Sparkles className="h-3.5 w-3.5 mr-1" />
                    {t("setUpAgents")}
                  </Button>
                )}
                <Button
                  variant="outline"
                  size="sm"
                  className="h-8 text-xs"
                  onClick={() => setAddCustomOpen(true)}
                >
                  <Plus className="h-3.5 w-3.5 mr-1" />
                  {t("addCustomAgent")}
                </Button>
              </div>
            </div>
          ),
          addCustomAgent: () => setAddCustomOpen(true),
          error: loadingError ? (
            <div className="mb-3 rounded-md border border-red-500/30 bg-red-500/5 px-3 py-2 text-xs text-red-400">
              {loadingError}
            </div>
          ) : null,
          list: agentListItems,
          listContainer: setAgentListContainer,
          selected: selectedAgentType,
          select: requestSelectAgent,
          recheck: recheckAgent,
          fix: fixAgentRow,
          reorder: {
            agents: sortedAgents,
            preview: handleReorder,
            busy: reordering,
            dragging,
            setDragging,
            commit: commitReorder,
          },
          detail:
            selectedAgent && selectedDraft ? (
              <div className="h-full flex flex-col">
                <div className="border-b px-4 py-3">
                  <div className="flex items-center justify-between gap-3">
                    {/* Below `sm` the badges take a line of their own under
                        the name; from `sm` up their wrapper steps aside
                        (`contents`) and they follow the name on its line. */}
                    <div className="min-w-0 flex flex-wrap items-center gap-2 sm:flex-nowrap">
                      <AgentIcon
                        agentType={selectedAgent.agent_type}
                        className="h-5 w-5"
                      />
                      <h3 className="text-sm font-semibold truncate">
                        {selectedAgent.name}
                      </h3>
                      <div className="flex basis-full flex-wrap items-center gap-2 sm:contents">
                        {isCustomAgentType(selectedAgent.agent_type) && (
                          <Badge variant="secondary" className="shrink-0">
                            {t("customAgentBadge")}
                          </Badge>
                        )}
                      </div>
                    </div>
                    {/* Removing a custom agent lives in the Advanced section,
                        not here: this line already carries the name, the
                        Custom badge and the enable switch. */}
                    <div className="flex items-center gap-2 shrink-0">
                      <button
                        type="button"
                        role="switch"
                        aria-checked={selectedDraft.enabled}
                        aria-label={t("status.agentEnabledSwitch", {
                          name: selectedAgent.name,
                        })}
                        title={
                          selectedDraft.enabled
                            ? t("actions.clickDisable", {
                                name: selectedAgent.name,
                              })
                            : t("actions.clickEnable", {
                                name: selectedAgent.name,
                              })
                        }
                        disabled={selectedIsSaving || selectedGrokSaving}
                        className={cn(
                          "relative inline-flex h-5 w-9 items-center rounded-4xl transition-colors",
                          selectedDraft.enabled
                            ? "bg-primary"
                            : "bg-muted-foreground/30",
                          selectedIsSaving && "cursor-not-allowed opacity-60"
                        )}
                        onClick={() => {
                          void setAgentEnabled(
                            selectedAgent,
                            !selectedDraft.enabled
                          )
                        }}
                      >
                        <span
                          className={cn(
                            "inline-block h-4 w-4 rounded-4xl bg-background shadow-sm transition-transform",
                            selectedDraft.enabled
                              ? "translate-x-4 rtl:-translate-x-4"
                              : "translate-x-0.5 rtl:-translate-x-0.5"
                          )}
                        />
                      </button>
                    </div>
                  </div>
                  <p className="mt-2 text-xs text-muted-foreground">
                    {selectedAgent.description}
                  </p>
                </div>

                <div className="flex-1 overflow-y-auto p-4 space-y-6">
                  {detailSections.map((section) => (
                    <AgentSettingsSection
                      key={section.id}
                      id={section.id}
                      title={t(section.titleKey)}
                      ownHeading={section.ownHeading}
                      collapsible={section.collapsedByDefault}
                      open={
                        !section.collapsedByDefault ||
                        Boolean(openSections[section.id])
                      }
                      onOpenChange={(open) =>
                        setOpenSections((prev) => ({
                          ...prev,
                          [section.id]: open,
                        }))
                      }
                    >
                      {sectionContent[section.id]}
                    </AgentSettingsSection>
                  ))}
                </div>

                <div className="flex flex-wrap items-center justify-end gap-2 border-t px-4 py-2.5">
                  {selectedDirty && (
                    <span className="me-auto flex items-center gap-1.5 text-2xs text-muted-foreground">
                      <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
                      {t("saveBar.unsaved")}
                    </span>
                  )}
                  {selectedDirty && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      disabled={selectedSaveBusy}
                      onClick={() =>
                        discardAgentDraft(selectedAgent.agent_type)
                      }
                    >
                      <Undo2 className="h-3.5 w-3.5" />
                      {t("saveBar.discard")}
                    </Button>
                  )}
                  <Button
                    size="sm"
                    disabled={selectedSaveBusy}
                    onClick={() => {
                      void saveSelected()
                    }}
                  >
                    {selectedSaveBusy ? (
                      <>
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        {t("actions.saving")}
                      </>
                    ) : (
                      <>
                        <Save className="h-3.5 w-3.5" />
                        {t("saveBar.save")}
                      </>
                    )}
                  </Button>
                </div>
              </div>
            ) : null,
          dialogs: loadingAgents ? null : dialogs,
        }}
      />
      {fixDialogs.dialogs}
    </>
  )
}
