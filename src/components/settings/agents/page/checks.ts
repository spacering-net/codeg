// Preflight checks as the page shows them: items, fixes, version checks.

import type { ReadinessSnapshot } from "@/lib/agent-contract/readiness"
import type {
  AcpAgentInfo,
  AdapterInfo,
  AgentLatestRelease,
  CheckStatus,
  FixAction,
  PreflightResult,
} from "@/lib/types"

import { acpText } from "./common"
import {
  isBehindRecommended,
  hasComparableVersion,
  isOpenCodeV1Release,
  latestReleaseOffer,
} from "./versions"

export interface AgentCheckState {
  result?: PreflightResult
  error?: string
}

export type RunningActionKind =
  | "download_binary"
  | "upgrade_binary"
  | "install_npx"
  | "upgrade_npx"
  | "uninstall_binary"
  | "uninstall_npx"
  | "redownload_binary"
  | "custom_install"
  | "upgrade_latest"
  | "install_uv"
  | "upgrade_system"

export type UiFixAction =
  | FixAction
  | {
      label: string
      kind:
        | "download_binary"
        | "upgrade_binary"
        | "install_npx"
        | "upgrade_npx"
        | "uninstall_binary"
        | "uninstall_npx"
        | "manage_opencode_plugins"
        | "custom_install"
        | "upgrade_system"
        // Payload is the version to install, not the agent type.
        | "upgrade_latest"
      payload: string
      // When true, the fix renders as a greyed-out button (e.g. the uvx
      // agent-install action while the uv runtime isn't ready yet).
      disabled?: boolean
    }

export interface UiCheckItem {
  check_id: string
  label: string
  status: CheckStatus
  message: string
  fixes: UiFixAction[]
}

/** How the installed version compares with the recommended one, and what can
 *  be done about it. */
export interface VersionCheck {
  status: CheckStatus
  message: string
  fixes: UiFixAction[]
  /** What there is for another version than the recommended one, after
   *  those. */
  footerFixes?: UiFixAction[]
}

/** A CLI the user installed, as readiness found it. */
export interface OwnCliCopy {
  path: string
  version?: string
}

/** The copy of the CLI `snapshot` starts, when it is the user's own. */
export function ownCliCopy(
  snapshot: ReadinessSnapshot | null | undefined
): OwnCliCopy | null {
  if (snapshot?.source?.origin !== "mine" || !snapshot.source.path) return null
  return { path: snapshot.source.path, version: snapshot.version }
}

/**
 * Fix kinds that run a package operation. Only one of these may run at a time
 * across ALL agents, so while any of them is busy anywhere, every button whose
 * kind is listed here is disabled — and dimmed, so the lockout is visible on
 * agents other than the busy one.
 */
export const PACKAGE_ACTION_FIX_KINDS: ReadonlyArray<UiFixAction["kind"]> = [
  "download_binary",
  "upgrade_binary",
  "install_npx",
  "upgrade_npx",
  "uninstall_binary",
  "uninstall_npx",
  "redownload_binary",
  "custom_install",
  "upgrade_latest",
  "install_uv",
  "upgrade_system",
]

/**
 * The explainer card for an agent codeg starts through a bridge installed on
 * its own: ZCode, whose bridge runs the official ZCode runtime the user
 * installs and signs in to. Without this card an installed bridge looks like
 * everything it takes.
 *
 * Returns `null` for every other agent (backend decides, via
 * `PreflightResult.adapter`), and while preflight hasn't resolved yet.
 *
 * Deliberately carries NO install action: the program's own row already has
 * one, and two install buttons in adjacent rows only breed doubt about which is
 * the right one.
 */
export function buildAcpAdapterCheck(
  adapter: AdapterInfo | null | undefined
): UiCheckItem | null {
  if (!adapter) return null
  // Installed → `pass`: the relationship stays documented for anyone who
  // wonders later, without nagging a working setup.
  const ready = adapter.adapter_installed && Boolean(adapter.native_path)
  return {
    check_id: "acp_adapter",
    label: acpText("adapter.label", "Adapter"),
    status: ready ? "pass" : "warn",
    message: acpText(
      "zcode.adapterInfo",
      "Codeg runs {adapterPackage} as an ACP bridge. Install and sign in to the official ZCode runtime first; the bridge uses its existing configuration.",
      { adapterPackage: adapter.adapter_package }
    ),
    fixes: [
      {
        label: acpText("adapter.learnMore", "Learn more"),
        kind: "open_url",
        payload: adapter.docs_url,
      },
    ],
  }
}

// `uvReady` reports whether the uv runtime (uvx) is installed — only meaningful
// for uvx agents (custom Python-package agents; built-in Hermes moved to the
// npm bridge). Derived from the uv preflight check by the caller. uvx agents
// need uv installed before their package can be prepared, so when uv isn't
// ready every managed install/upgrade action is surfaced disabled and the
// user is pointed at the separate "Install uv" preflight action.
//
// `latestRelease` is the unreviewed latest release looked up when the user
// opened this agent, if one was found (see `latestReleaseOffer`).
export function buildVersionCheck(
  agent: AcpAgentInfo,
  uvReady: boolean = true,
  latestRelease: AgentLatestRelease | null = null,
  // For a `system` agent: whether the preflight found the user's install
  // (its `system_cli` check), or `undefined` before a preflight has answered.
  systemCliFound?: boolean,
  // For a `native` agent: the user's own copy of the CLI, when that is the one
  // Codeg starts.
  ownCopy?: OwnCliCopy | null
): VersionCheck | null {
  // An agent codeg launches but never installs (Kiro CLI): no pin to compare
  // against, and installing or removing it is its own installer's job. The
  // row says whether the user's install was found — where to get it when it
  // was not — and upgrades it in place through the vendor's own updater, so
  // the copy the terminal runs and the one Codeg launches stay the same.
  if (agent.distribution_type === "system") {
    const installed = agent.installed_version
    // Whether the install is there is the preflight's call: it resolves the
    // very binary a launch would run. The version is only what `--version`
    // printed — it can come back empty for a CLI that is present (a probe
    // that timed out, say right after an update) and stay set after the CLI
    // was removed (a refresh keeps the last version it saw). Without a
    // preflight answer yet, a known version is the evidence there is.
    const found = systemCliFound ?? Boolean(installed)
    if (found) {
      return {
        status: "pass",
        message: agent.supports_self_update
          ? acpText(
              "version.systemInstalledUpdatable",
              "Official install; Upgrade runs its own updater."
            )
          : acpText(
              "version.systemInstalled",
              "Managed by its own installer; Codeg launches it as-is."
            ),
        fixes: agent.supports_self_update
          ? [
              {
                label: acpText("actions.upgrade", "Upgrade"),
                kind: "upgrade_system",
                payload: agent.agent_type,
              },
            ]
          : [],
      }
    }
    return {
      status: "fail",
      message: acpText(
        "version.systemMissing",
        "Not found on this machine. Install it with the official installer, then refresh."
      ),
      fixes: agent.install_url
        ? [
            {
              label: acpText("actions.installGuide", "Install guide"),
              kind: "open_url",
              payload: agent.install_url,
            },
          ]
        : [],
    }
  }
  if (
    agent.distribution_type !== "binary" &&
    agent.distribution_type !== "npx" &&
    agent.distribution_type !== "uvx" &&
    agent.distribution_type !== "native"
  )
    return null

  // The user's own copy is theirs to update and remove: Codeg starts it and
  // offers neither. Moving to a copy of Codeg's is the panel's own button.
  if (agent.distribution_type === "native" && ownCopy) return null

  // A manually written definition has no registry behind it: its stored
  // version is whatever the user typed, nothing to compare with.
  const manualSource = agent.custom_source === "manual"
  const installAction: RunningActionKind =
    agent.distribution_type === "binary" ? "download_binary" : "install_npx"
  const upgradeAction: RunningActionKind =
    agent.distribution_type === "binary" ? "upgrade_binary" : "upgrade_npx"
  const uninstallAction: RunningActionKind =
    agent.distribution_type === "binary" ? "uninstall_binary" : "uninstall_npx"

  // uvx agents need the uv runtime before any managed install/upgrade can
  // run. Surface a single blocked state pointing at the separate "Install
  // uv" preflight action below, with the agent-install action shown disabled.
  // This covers both the fresh case (available=false) and the rare system-CLI
  // case (available=true via the agent's own PATH CLI, but uvx still missing).
  // Uninstall stays available even without uv — it only clears the prepared
  // marker — so a prepared package can still be removed when uv is gone.
  if (agent.distribution_type === "uvx" && !uvReady) {
    const blockedFixes: UiFixAction[] = [
      {
        label: acpText("actions.install", "Install"),
        kind: installAction,
        payload: agent.agent_type,
        disabled: true,
      },
    ]
    if (agent.installed_version) {
      blockedFixes.push({
        label: acpText("actions.uninstall", "Uninstall"),
        kind: uninstallAction,
        payload: agent.agent_type,
      })
    }
    return {
      status: "warn",
      message: acpText(
        "version.uvxNotReady",
        "uv isn't installed; install it via the uv check below."
      ),
      fixes: blockedFixes,
    }
  }

  // Only binary agents can be genuinely platform-unsupported (no binary for
  // this platform). uvx runs everywhere — a uvx agent that reaches here (uv
  // treated as ready, i.e. preflight unknown) falls through to an actionable
  // install rather than a dead-end "unsupported" message.
  if (!agent.available && agent.distribution_type !== "uvx") {
    return {
      status: "fail",
      message: acpText(
        "version.platformUnsupported",
        "Current platform does not support this agent."
      ),
      fixes: [],
    }
  }

  // Custom-version install is offered in every installable state (and stays
  // available after a version is installed, so users can switch versions).
  //
  // The backend decides, because the condition is a property of the download
  // URL rather than of the distribution kind: a binary agent's custom install
  // substitutes the requested version into the pinned URL, which only yields a
  // different archive when the pinned version appears in it. Inferring support
  // from `binary && registry_version` — as this did — offered an install that
  // downloaded the same bytes and cached them under the number the user typed
  // for the agents whose archives carried an opaque build id instead of the
  // release.
  const supportsCustomInstall = agent.supports_custom_version
  const customInstallFix: UiFixAction = {
    label: acpText("actions.customInstall", "Custom install"),
    kind: "custom_install",
    payload: agent.agent_type,
  }
  // Offered next to Custom install: both install a version other than the
  // recommended one, through the same path. The offer never changes a branch's
  // status, which still judges the installed version against the recommended
  // one.
  const latestVersion = latestReleaseOffer(agent, latestRelease)
  const footerFixes: UiFixAction[] = []
  if (latestVersion) {
    footerFixes.push({
      label: acpText(
        "actions.upgradeToLatest",
        "Upgrade to unreviewed latest {version}",
        { version: latestVersion }
      ),
      kind: "upgrade_latest",
      payload: latestVersion,
    })
  }
  if (supportsCustomInstall) footerFixes.push(customInstallFix)

  if (!agent.installed_version) {
    return {
      status: "fail",
      message: acpText("version.clickInstall", "Click Install on the right."),
      fixes: [
        {
          label: acpText("actions.install", "Install"),
          kind: installAction,
          payload: agent.agent_type,
        },
      ],
      footerFixes,
    }
  }

  // Manual definitions stop here: installed is the whole story, and the
  // registry-comparison branches below would only manufacture "upgrade
  // available" noise against a user-typed version.
  if (manualSource) {
    return {
      status: "pass",
      message: acpText("version.localInstalled", "Installed."),
      fixes: [
        {
          label: acpText("actions.uninstall", "Uninstall"),
          kind: uninstallAction,
          payload: agent.agent_type,
        },
      ],
      footerFixes,
    }
  }

  if (
    agent.registry_version &&
    hasComparableVersion(agent.registry_version) &&
    !hasComparableVersion(agent.installed_version)
  ) {
    return {
      status: "warn",
      message: acpText(
        "version.localUnrecognized",
        "Local version not comparable; upgrade to reinstall."
      ),
      fixes: [
        {
          label: acpText("actions.upgrade", "Upgrade"),
          kind: upgradeAction,
          payload: agent.agent_type,
        },
        {
          label: acpText("actions.uninstall", "Uninstall"),
          kind: uninstallAction,
          payload: agent.agent_type,
        },
      ],
      footerFixes,
    }
  }

  // codeg runs OpenCode 2 and refuses a 1.x build at launch (the backend's
  // `opencode_launch`), so a 1.x install is not merely behind: no session opens
  // until it is upgraded. Say so instead of offering the upgrade as optional.
  if (
    agent.agent_type === "open_code" &&
    hasComparableVersion(agent.installed_version) &&
    isOpenCodeV1Release(agent.installed_version)
  ) {
    return {
      status: "fail",
      message: acpText(
        "version.openCodeV1Unsupported",
        "OpenCode 1.x is unsupported; upgrade to OpenCode 2 to open sessions."
      ),
      fixes: [
        {
          label: acpText("actions.upgrade", "Upgrade"),
          kind: upgradeAction,
          payload: agent.agent_type,
        },
        {
          label: acpText("actions.uninstall", "Uninstall"),
          kind: uninstallAction,
          payload: agent.agent_type,
        },
      ],
      footerFixes,
    }
  }

  if (
    hasComparableVersion(agent.registry_version) &&
    hasComparableVersion(agent.installed_version) &&
    isBehindRecommended(agent.installed_version, agent.registry_version)
  ) {
    return {
      status: "warn",
      message: acpText("version.upgradeAvailable", "Upgrade available."),
      fixes: [
        {
          label: acpText("actions.upgrade", "Upgrade"),
          kind: upgradeAction,
          payload: agent.agent_type,
        },
        {
          label: acpText("actions.uninstall", "Uninstall"),
          kind: uninstallAction,
          payload: agent.agent_type,
        },
      ],
      footerFixes,
    }
  }

  if (!agent.registry_version) {
    return {
      status: "warn",
      message: acpText(
        "version.recommendedUnavailable",
        "No recommended version is available."
      ),
      fixes: [
        {
          label: acpText("actions.uninstall", "Uninstall"),
          kind: uninstallAction,
          payload: agent.agent_type,
        },
      ],
      footerFixes,
    }
  }

  // At or past the recommended version. "Already latest" would contradict an
  // offer of a newer release beside it, so name the newer release instead.
  return {
    status: "pass",
    message: latestVersion
      ? acpText(
          "version.unreviewedAvailable",
          "A newer, unreviewed release is available."
        )
      : acpText("version.latest", "Already latest."),
    fixes: [
      {
        label: acpText("actions.uninstall", "Uninstall"),
        kind: uninstallAction,
        payload: agent.agent_type,
      },
    ],
    footerFixes,
  }
}

export interface AgentCheckList {
  /** `null`: the copy Codeg starts is the user's own business. */
  version: VersionCheck | null
  /** What the agent needs besides itself. */
  others: UiCheckItem[]
}

export function getAgentChecks(
  agent: AcpAgentInfo,
  current?: AgentCheckState,
  latestRelease?: AgentLatestRelease | null,
  ownCopy?: OwnCliCopy | null
): AgentCheckList {
  // For uvx agents, only treat uv as not-ready when the preflight result is
  // present AND its uv check isn't passing. With no result yet (or an errored
  // preflight) stay optimistic — otherwise we'd block the version-status
  // install while the "Install uv" button (which lives in that same preflight
  // result) is absent, a dead end. When the result IS present, the button is
  // present alongside it, so blocking is always paired with an actionable fix.
  const uvCheck = current?.result?.checks?.find(
    (check) => check.check_id === "uv_available"
  )
  const uvReady =
    agent.distribution_type !== "uvx" || !uvCheck || uvCheck.status === "pass"
  const systemCliCheck = current?.result?.checks?.find(
    (check) => check.check_id === "system_cli"
  )
  const version = buildVersionCheck(
    agent,
    uvReady,
    latestRelease ?? null,
    systemCliCheck ? systemCliCheck.status === "pass" : undefined,
    ownCopy
  )
  // The adapter explainer goes FIRST: it says what the bridge needs.
  const adapter = buildAcpAdapterCheck(current?.result?.adapter)
  const others: UiCheckItem[] = current?.result?.checks ?? []
  return { version, others: adapter ? [adapter, ...others] : others }
}
