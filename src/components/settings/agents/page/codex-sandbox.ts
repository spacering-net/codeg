// Codex's sandbox and approval settings: the choices, and what a change sends.

import type {
  CodexGranularApproval,
  CodexSandboxSettings,
  CodexSandboxStructuredConfig,
} from "@/lib/types"

/** `approval_policy` choices. The two presets are `AskForApproval`'s plain
 * string variants codex still accepts; `granular` is its table variant and
 * reveals five switches. (`on-failure` is only a legacy serde alias of
 * `on-request` upstream, so it is normalized away by the backend rather than
 * offered here.) */
export const CODEX_APPROVAL_POLICY_VALUES = [
  "on-request",
  "never",
  "granular",
] as const

/** The string variant codex retired: a config.toml carrying it makes codex
 * refuse to load its config, so no Codex session starts. Never offered; shown
 * only when config.toml already has it, so the user can see it has to go. */
export const CODEX_RETIRED_APPROVAL_POLICY = "untrusted"

/** `SandboxMode`'s complete upstream vocabulary. */
export const CODEX_SANDBOX_MODE_VALUES = [
  "read-only",
  "workspace-write",
  "danger-full-access",
] as const

/** The five `granular` flags, in the order they are shown. */
export const CODEX_GRANULAR_KEYS = [
  "sandbox_approval",
  "rules",
  "skill_approval",
  "request_permissions",
  "mcp_elicitations",
] as const

const CODEX_GRANULAR_DEFAULT: CodexGranularApproval = {
  sandbox_approval: true,
  rules: true,
  skill_approval: false,
  request_permissions: false,
  mcp_elicitations: true,
}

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

/** What config.toml holds; nothing set while there is no file. */
export function codexSandboxOf(
  settings: CodexSandboxSettings | null
): CodexSandboxSettings {
  return settings ?? NOTHING_SET
}

/** codex resolves a RELATIVE `writable_roots` entry against `CODEX_HOME`
 * instead of rejecting it, so `docs` would silently grant write access to
 * `~/.codex/docs`. Absolute-only is enforced here (and again server-side).
 * Both POSIX and Windows shapes are accepted regardless of host, since
 * config.toml is portable. */
function isAbsoluteWritableRoot(value: string): boolean {
  const trimmed = value.trim()
  if (trimmed.startsWith("/") || trimmed.startsWith("\\\\")) return true
  return /^[A-Za-z]:[\\/]/.test(trimmed)
}

/** One path per line → trimmed, de-blanked list. */
export function parseWritableRootsText(text: string): string[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
}

/** The first relative entry, or null when every entry is absolute. */
export function firstRelativeWritableRoot(text: string): string | null {
  return (
    parseWritableRootsText(text).find(
      (root) => !isAbsoluteWritableRoot(root)
    ) ?? null
  )
}

/** Whether the workspace-write sub-group applies. `sandbox_mode` unset falls
 * back to `workspace-write` for any directory carrying a `[projects]` trust
 * decision (which codeg writes for every folder it opens), so "unset" keeps the
 * group live rather than greying out the very knobs the fallback uses. */
export function codexWorkspaceWriteApplies(mode: string | null): boolean {
  return !mode || mode === "workspace-write"
}

/** A change to these settings: what is sent, which names only what moved, and
 *  what the page shows of it. */
export interface CodexSandboxChange {
  patch: CodexSandboxStructuredConfig
  shown: CodexSandboxSettings
}

/** `policy` empty: the key goes. Its two forms are one key upstream, so both
 *  are sent whenever either changes, one of them `null`. */
export function codexApprovalChange(
  held: CodexSandboxSettings,
  policy: string,
  granular?: CodexGranularApproval
): CodexSandboxChange {
  const table =
    policy === "granular"
      ? (granular ?? held.granular ?? CODEX_GRANULAR_DEFAULT)
      : null
  const preset = table || policy === "" ? null : policy
  return {
    patch: { approvalPolicy: preset, granular: table },
    shown: { ...held, approval_policy: preset, granular: table },
  }
}

/** `mode` empty: the key goes. */
export function codexSandboxModeChange(
  held: CodexSandboxSettings,
  mode: string
): CodexSandboxChange {
  const sandboxMode = mode || null
  return {
    patch: { sandboxMode },
    shown: { ...held, sandbox_mode: sandboxMode },
  }
}

/** The switches of `[sandbox_workspace_write]`, as config.toml and as the
 *  save name them. */
export const CODEX_WORKSPACE_SWITCHES = {
  network_access: "networkAccess",
  exclude_tmpdir_env_var: "excludeTmpdirEnvVar",
  exclude_slash_tmp: "excludeSlashTmp",
} as const
export type CodexWorkspaceSwitch = keyof typeof CODEX_WORKSPACE_SWITCHES

export function codexWorkspaceSwitchChange(
  held: CodexSandboxSettings,
  key: CodexWorkspaceSwitch,
  on: boolean
): CodexSandboxChange {
  return {
    patch: { [CODEX_WORKSPACE_SWITCHES[key]]: on },
    shown: {
      ...held,
      workspace_write: { ...held.workspace_write, [key]: on },
    },
  }
}

export function codexWritableRootsChange(
  held: CodexSandboxSettings,
  text: string
): CodexSandboxChange {
  const writableRoots = parseWritableRootsText(text)
  return {
    patch: { writableRoots },
    shown: {
      ...held,
      workspace_write: {
        ...held.workspace_write,
        writable_roots: writableRoots,
      },
    },
  }
}
