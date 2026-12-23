/**
 * Every extension command and event, one function each
 * (`contract-draft/commands.md`, frozen). Components and stores call the
 * backend only through here.
 *
 * - The command name is the Tauri command and the Web route
 *   (`POST /api/<command>`), so `getTransport().call` reaches it in every
 *   mode. `getTransport()` is read per call: a remote window's transport is
 *   configured after the module loads.
 * - Argument keys are camelCase; an absent optional argument is sent as
 *   `null`.
 * - With the "Experimental: Extensions" switch off every command rejects
 *   (`isExtensionsDisabledError`); callers do not call them then.
 * - A request that reached an extension answers a `CallOutcome`; it rejects
 *   only when it never got there (see `./errors`).
 */

import {
  getShellTransport,
  getTransport,
  type UnsubscribeFn,
} from "@/lib/transport"

import type {
  CallOutcome,
  ConsentSha256,
  ContribKind,
  ContributionDelta,
  ContributionDeltas,
  ContributionSnapshot,
  ContributionsChanged,
  DevLinkResponse,
  DevUnlinkResponse,
  ExtensionDetail,
  ExtensionId,
  ExtensionListItem,
  ExtensionSourcesView,
  ExtensionNotification,
  ExtensionUpdateStatus,
  FrameDocument,
  IndexListing,
  IndexStatus,
  InstallConfirmResponse,
  InstallPreviewResponse,
  InstallsChanged,
  InstanceId,
  LogsResponse,
  OpenPanelRequest,
  PanelContext,
  PanelKey,
  SettingKey,
  SettingsTarget,
  SettingsView,
  SourceSpec,
  TimelineChanged,
  TimelineItem,
  UninstallResponse,
  UpdatePreviewResponse,
} from "./types.gen"

// ---------------------------------------------------------------------------
// Event names (`codeg_extension::contrib`)
// ---------------------------------------------------------------------------

/** Refetch the contributions snapshot. Payload: `ContributionsChanged`. */
export const CONTRIBUTIONS_CHANGED_EVENT = "extensions://changed"
/** A seq-numbered contributions delta. Payload: `ContributionDelta`. */
export const CONTRIBUTIONS_DELTA_EVENT = "extensions://delta"
/** An extension asked to open one of its panels. Payload: `OpenPanelRequest`. */
export const OPEN_PANEL_EVENT = "extensions://open-panel"
/** An extension's toast (`notify/toast`), or its system notification on a
 *  server backend (`notify/system`). Payload: `ExtensionNotification`. */
export const NOTIFY_EVENT = "extensions://notify"
/** The extensions list changed (installed, removed, enabled, its status or
 *  runtime state). Payload: `InstallsChanged`. */
export const INSTALLS_CHANGED_EVENT = "extensions://installs-changed"
/** A conversation's extension timeline items changed (phase two). Payload:
 *  `TimelineChanged`. */
export const TIMELINE_CHANGED_EVENT = "extensions://timeline-changed"

// ---------------------------------------------------------------------------
// Timeouts. Web defaults to 60 s and the remote-desktop proxy to 30 s; these
// commands may legitimately take longer on the backend.
// ---------------------------------------------------------------------------

/** Panel requests, commands and frame calls: 30 s at the extension, plus
 *  starting an on-demand process first. */
const EXTENSION_CALL_TIMEOUT_MS = 45_000
/** Resolving, downloading, unpacking and checking a package. */
const INSTALL_TIMEOUT_MS = 10 * 60_000
/** Fetching indexes, checking updates, loading a development folder. */
const NETWORK_TIMEOUT_MS = 2 * 60_000
/** `codeg_extension::cli_wire::MAX_LOG_WAIT_MS`. */
export const MAX_LOG_WAIT_MS = 25_000

// ---------------------------------------------------------------------------
// The "Experimental: Extensions" switch (`contract-draft/switch.md`)
// ---------------------------------------------------------------------------

/** Mirror of Rust `crate::commands::experimental::ExperimentalSettings`. */
export interface ExperimentalSettings {
  /** "Experimental: Extensions". */
  extensions: boolean
}

/** Mirror of Rust `ExperimentalFeature`. */
export type ExperimentalFeature = "extensions"

/** Sent after every successful `set_experimental_feature`, to every window
 *  and every web client. Payload: `ExperimentalSettings`. */
export const EXPERIMENTAL_SETTINGS_CHANGED_EVENT =
  "experimental-settings://changed"

/** The stored experimental settings. Works with the switch off. */
export async function getExperimentalSettings(): Promise<ExperimentalSettings> {
  return getTransport().call<ExperimentalSettings>("get_experimental_settings")
}

/** Turn one experimental feature on or off; answers the whole set as stored. */
export async function setExperimentalFeature(
  feature: ExperimentalFeature,
  enabled: boolean
): Promise<ExperimentalSettings> {
  return getTransport().call<ExperimentalSettings>("set_experimental_feature", {
    feature,
    enabled,
  })
}

// ---------------------------------------------------------------------------
// Contributions and panels (commands 1–7)
// ---------------------------------------------------------------------------

/** 1. Every enabled extension's contributions, atomically with `seq`. */
export async function getContributions(): Promise<ContributionSnapshot> {
  return getTransport().call<ContributionSnapshot>("extensions_contributions")
}

/** The language this window shows (`zh-CN`): what extensions are told when
 *  the language follows the system, which only the interface can resolve. */
export async function setExtensionsShownLocale(locale: string): Promise<void> {
  await getTransport().call<null>("extensions_set_shown_locale", { locale })
}

/** 2. The buffered deltas after `after` in `generation`; `complete: false`
 *  means refetch the snapshot. */
export async function getContributionDeltas(
  generation: string,
  after: number
): Promise<ContributionDeltas> {
  return getTransport().call<ContributionDeltas>(
    "extensions_contribution_deltas",
    { generation, after }
  )
}

/** 3. A declarative panel's action → the process's `panel/request`. */
export async function panelRequest(args: {
  key: PanelKey
  name: string
  input?: unknown
  context?: PanelContext | null
}): Promise<CallOutcome> {
  return getTransport().call<CallOutcome>(
    "extensions_panel_request",
    {
      key: args.key,
      name: args.name,
      input: args.input ?? null,
      context: args.context ?? null,
    },
    { timeoutMs: EXTENSION_CALL_TIMEOUT_MS }
  )
}

/** 4. Run an extension command (palette, keybinding, status bar click). */
export async function invokeCommand(args: {
  instance: InstanceId
  command: string
  args?: unknown
}): Promise<CallOutcome> {
  return getTransport().call<CallOutcome>(
    "extensions_command_invoke",
    {
      instance: args.instance,
      command: args.command,
      args: args.args ?? null,
    },
    { timeoutMs: EXTENSION_CALL_TIMEOUT_MS }
  )
}

/**
 * 5. An iframe panel's document, ready for `srcdoc`, and its registration.
 * With `resourceBase` (P7b, CCR FR2-1) the frame may also load its `ui/`
 * files from that URL prefix; without it the panel is single-file (P7a) and
 * the argument is not sent.
 */
export async function openFrame(
  key: PanelKey,
  resourceBase?: string | null
): Promise<FrameDocument> {
  return getTransport().call<FrameDocument>(
    "extensions_frame_open",
    resourceBase ? { key, resourceBase } : { key },
    { timeoutMs: EXTENSION_CALL_TIMEOUT_MS }
  )
}

/**
 * 5b. Desktop only (CCR FR2-1): where this desktop serves iframe panels'
 * resources — its own frames (`connectionId` `null`) or a remote
 * connection's. Always the local desktop, also from a remote window, so it
 * goes through the shell transport. A browser has no such command: its base
 * is the server's own `/api/extensions/frame/`.
 */
export async function frameResourceBase(
  connectionId: number | null
): Promise<string> {
  return getShellTransport().call<string>("extensions_frame_resource_base", {
    connectionId,
  })
}

/** 6. A call an iframe sent on its port (`frame/request` or a host method). */
export async function callFrame(args: {
  frameId: string
  method: string
  params?: unknown
  context?: PanelContext | null
}): Promise<CallOutcome> {
  return getTransport().call<CallOutcome>(
    "extensions_frame_call",
    {
      frameId: args.frameId,
      method: args.method,
      params: args.params ?? null,
      context: args.context ?? null,
    },
    { timeoutMs: EXTENSION_CALL_TIMEOUT_MS }
  )
}

/** 7. Forget an iframe's registration (closed or rebuilt). */
export async function closeFrame(frameId: string): Promise<void> {
  await getTransport().call<null>("extensions_frame_close", { frameId })
}

// ---------------------------------------------------------------------------
// Install and manage (commands 8–33)
// ---------------------------------------------------------------------------

/** 8. Installed extensions and development links. */
export async function listExtensions(): Promise<ExtensionListItem[]> {
  return getTransport().call<ExtensionListItem[]>("extensions_list")
}

/** 9. One extension's detail page. */
export async function getExtension(
  instance: InstanceId
): Promise<ExtensionDetail> {
  return getTransport().call<ExtensionDetail>("extensions_get", { instance })
}

/** 10. Recognize what the user typed as a source (offline). */
export async function parseSource(input: string): Promise<SourceSpec> {
  return getTransport().call<SourceSpec>("extensions_parse_source", { input })
}

/** 11. Download, unpack and check a source; answers the preview to consent to. */
export async function previewInstall(
  source: SourceSpec
): Promise<InstallPreviewResponse> {
  return getTransport().call<InstallPreviewResponse>(
    "extensions_preview_install",
    { source },
    { timeoutMs: INSTALL_TIMEOUT_MS }
  )
}

/** 12. Preview the update of an installed extension from its recorded source. */
export async function previewUpdate(
  id: ExtensionId
): Promise<UpdatePreviewResponse> {
  return getTransport().call<UpdatePreviewResponse>(
    "extensions_preview_update",
    { id },
    { timeoutMs: INSTALL_TIMEOUT_MS }
  )
}

/** 13. Install the staged bytes of a preview the user consented to. */
export async function confirmInstall(
  previewId: string,
  consent: ConsentSha256
): Promise<InstallConfirmResponse> {
  return getTransport().call<InstallConfirmResponse>(
    "extensions_confirm_install",
    { previewId, consent },
    { timeoutMs: INSTALL_TIMEOUT_MS }
  )
}

/** 14. Drop a preview and its staged files. */
export async function discardPreview(previewId: string): Promise<void> {
  await getTransport().call<null>("extensions_discard_preview", { previewId })
}

/** 15. Enable or disable an installed extension. */
export async function setExtensionEnabled(
  id: ExtensionId,
  enabled: boolean
): Promise<ExtensionListItem> {
  return getTransport().call<ExtensionListItem>("extensions_set_enabled", {
    id,
    enabled,
  })
}

/** 16. Uninstall: files, data, settings and setting secrets. */
export async function uninstallExtension(
  id: ExtensionId
): Promise<UninstallResponse> {
  return getTransport().call<UninstallResponse>("extensions_uninstall", { id })
}

/** 17. Restart (also "try again" after an error). */
export async function restartExtension(
  instance: InstanceId
): Promise<ExtensionListItem> {
  return getTransport().call<ExtensionListItem>(
    "extensions_restart",
    { instance },
    { timeoutMs: EXTENSION_CALL_TIMEOUT_MS }
  )
}

/** 18. Check for updates now (`id` absent = every installed one). */
export async function checkExtensionUpdates(
  id?: ExtensionId | null
): Promise<ExtensionUpdateStatus[]> {
  return getTransport().call<ExtensionUpdateStatus[]>(
    "extensions_check_updates",
    { id: id ?? null },
    { timeoutMs: NETWORK_TIMEOUT_MS }
  )
}

/**
 * 19. Log lines after `after` (`0` = the oldest kept). With `waitMs` (at
 * most {@link MAX_LOG_WAIT_MS}) the backend holds the answer until a line
 * arrives: "follow" is this in a loop. `signal` cancels the read (in a
 * browser, the request is aborted and its connection freed).
 */
export async function getExtensionLogs(
  instance: InstanceId,
  after: number,
  waitMs?: number | null,
  signal?: AbortSignal
): Promise<LogsResponse> {
  const wait =
    waitMs == null ? null : Math.max(0, Math.min(waitMs, MAX_LOG_WAIT_MS))
  return getTransport().call<LogsResponse>(
    "extensions_logs",
    { instance, after, waitMs: wait },
    { timeoutMs: wait == null ? undefined : wait + 15_000, signal }
  )
}

/** 20. What the settings form shows. */
export async function getExtensionSettings(
  instance: InstanceId
): Promise<SettingsView> {
  return getTransport().call<SettingsView>("extensions_settings_get", {
    instance,
  })
}

/** 21. Replace the non-secret values; `target` is the generation read. */
export async function saveExtensionSettings(
  instance: InstanceId,
  target: SettingsTarget,
  values: Record<string, unknown>
): Promise<SettingsView> {
  return getTransport().call<SettingsView>("extensions_settings_save", {
    instance,
    target,
    values,
  })
}

/** 22. Non-secret values back to the schema's defaults. */
export async function resetExtensionSettings(
  instance: InstanceId,
  target: SettingsTarget
): Promise<SettingsView> {
  return getTransport().call<SettingsView>("extensions_settings_reset", {
    instance,
    target,
  })
}

/** 23. Set (`value`) or clear (`null`) one secret setting. */
export async function setExtensionSettingSecret(
  instance: InstanceId,
  target: SettingsTarget,
  key: SettingKey,
  value: string | null
): Promise<SettingsView> {
  return getTransport().call<SettingsView>("extensions_settings_set_secret", {
    instance,
    target,
    key,
    value,
  })
}

/** 24. The "answer permissions automatically" switch. */
export async function setAutoAnswerPermissions(
  instance: InstanceId,
  enabled: boolean
): Promise<void> {
  await getTransport().call<null>("extensions_set_auto_answer_permissions", {
    instance,
    enabled,
  })
}

/** Whether the extension's pages stay mounted while another page is shown:
 *  the user's choice, over the manifest's `keepPagesAlive`. */
export async function setKeepPagesAlive(
  instance: InstanceId,
  enabled: boolean
): Promise<void> {
  await getTransport().call<null>("extensions_set_keep_pages_alive", {
    instance,
    enabled,
  })
}

/** The web sites `instance`'s iframe panels may open with `ui/openUrl`
 *  without asking (sorted). */
export async function getOpenUrlOrigins(
  instance: InstanceId
): Promise<string[]> {
  return getTransport().call<string[]>("extensions_open_url_origins", {
    instance,
  })
}

/** Always allow (`allowed`) one web site (`https://host[:port]`) for
 *  `ui/openUrl`, or stop allowing it; answers the new list. */
export async function setOpenUrlOrigin(
  instance: InstanceId,
  origin: string,
  allowed: boolean
): Promise<string[]> {
  return getTransport().call<string[]>("extensions_set_open_url_origin", {
    instance,
    origin,
    allowed,
  })
}

/** 25. The "extension sources" settings. */
export async function getExtensionSources(): Promise<ExtensionSourcesView> {
  return getTransport().call<ExtensionSourcesView>("extensions_sources_get")
}

/** 26. Add an index and fetch it once. */
export async function addExtensionIndex(url: string): Promise<IndexStatus> {
  return getTransport().call<IndexStatus>(
    "extensions_index_add",
    { url },
    { timeoutMs: NETWORK_TIMEOUT_MS }
  )
}

/** 27. Remove an index. */
export async function removeExtensionIndex(url: string): Promise<void> {
  await getTransport().call<null>("extensions_index_remove", { url })
}

/** 28. Fetch one index again (`url` absent = all). */
export async function refreshExtensionIndexes(
  url?: string | null
): Promise<IndexStatus[]> {
  return getTransport().call<IndexStatus[]>(
    "extensions_index_refresh",
    { url: url ?? null },
    { timeoutMs: NETWORK_TIMEOUT_MS }
  )
}

/** 29. One index's entries, for the discovery page. */
export async function getExtensionIndexEntries(
  url: string
): Promise<IndexListing> {
  return getTransport().call<IndexListing>(
    "extensions_index_entries",
    { url },
    { timeoutMs: NETWORK_TIMEOUT_MS }
  )
}

/** 30. The npm registry (`null` = npm's public one). */
export async function setNpmRegistry(
  url: string | null
): Promise<ExtensionSourcesView> {
  return getTransport().call<ExtensionSourcesView>(
    "extensions_npm_set_registry",
    { url }
  )
}

/** 31. The registry's token (`null` clears it). Never echoed back. */
export async function setNpmToken(
  token: string | null
): Promise<ExtensionSourcesView> {
  return getTransport().call<ExtensionSourcesView>("extensions_npm_set_token", {
    token,
  })
}

/**
 * 32. Link a folder on the backend's machine for development. Without
 * `consent` (or with a stale one) it answers `consentRequired` and a preview;
 * call again with the preview's `consentSha256`.
 */
export async function linkDevFolder(
  path: string,
  consent?: ConsentSha256 | null
): Promise<DevLinkResponse> {
  return getTransport().call<DevLinkResponse>(
    "extensions_dev_link",
    { path, consent: consent ?? null },
    { timeoutMs: NETWORK_TIMEOUT_MS }
  )
}

/** 33. Unlink a development folder; the installed copy resumes. */
export async function unlinkDevFolder(
  id: ExtensionId
): Promise<DevUnlinkResponse> {
  return getTransport().call<DevUnlinkResponse>("extensions_dev_unlink", {
    id,
  })
}

// ---------------------------------------------------------------------------
// Phase two (plan §8.5, `ext-contract-v2`)
// ---------------------------------------------------------------------------

/**
 * 34. A phase-two mount point's request to an extension's process
 * (`contrib/request`): slash commands, attachment sources, tool renderers,
 * workspace badges, new-workspace items, usage. The `ok` value is already
 * validated against the kind's result type (`SlashCommandResult`, …).
 */
export async function contribRequest(args: {
  instance: InstanceId
  kind: ContribKind
  id: string
  input?: unknown
}): Promise<CallOutcome> {
  return getTransport().call<CallOutcome>(
    "extensions_contrib_request",
    {
      instance: args.instance,
      kind: args.kind,
      id: args.id,
      input: args.input ?? null,
    },
    { timeoutMs: EXTENSION_CALL_TIMEOUT_MS }
  )
}

/** 35. A conversation's extension timeline items, oldest first. */
export async function listTimelineItems(
  conversationId: string
): Promise<TimelineItem[]> {
  return getTransport().call<TimelineItem[]>("extensions_timeline_items", {
    conversationId,
  })
}

// ---------------------------------------------------------------------------
// Events. Each resolves once the subscription is live (Web: after the
// server's `__ready__`); subscribe first, read the snapshot second.
// ---------------------------------------------------------------------------

export async function onContributionsChanged(
  handler: (payload: ContributionsChanged) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<ContributionsChanged>(
    CONTRIBUTIONS_CHANGED_EVENT,
    handler
  )
}

export async function onContributionDelta(
  handler: (payload: ContributionDelta) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<ContributionDelta>(
    CONTRIBUTIONS_DELTA_EVENT,
    handler
  )
}

export async function onOpenPanel(
  handler: (payload: OpenPanelRequest) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<OpenPanelRequest>(OPEN_PANEL_EVENT, handler)
}

export async function onExtensionNotification(
  handler: (payload: ExtensionNotification) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<ExtensionNotification>(NOTIFY_EVENT, handler)
}

export async function onInstallsChanged(
  handler: (payload: InstallsChanged) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<InstallsChanged>(
    INSTALLS_CHANGED_EVENT,
    handler
  )
}

export async function onExperimentalSettingsChanged(
  handler: (payload: ExperimentalSettings) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<ExperimentalSettings>(
    EXPERIMENTAL_SETTINGS_CHANGED_EVENT,
    handler
  )
}

export async function onTimelineChanged(
  handler: (payload: TimelineChanged) => void
): Promise<UnsubscribeFn> {
  return getTransport().subscribe<TimelineChanged>(
    TIMELINE_CHANGED_EVENT,
    handler
  )
}
