// Codex's sandbox and approval group: choices, draft fields, payload.

import type {
  CodexGranularApproval,
  CodexSandboxStructuredConfig,
} from "@/lib/types"

import { acpText } from "./common"

/** The draft value meaning "leave the key out of config.toml", i.e. let codex
 * apply its own default. */
export const CODEX_SANDBOX_UNSET = ""

/** Radix Select rejects "" as an item value, so the unset choice travels
 * through the widget under this sentinel and is mapped back on change. */
export const CODEX_SANDBOX_UNSET_OPTION = "__codex_unset__"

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

export type CodexApprovalPolicyChoice =
  | typeof CODEX_SANDBOX_UNSET
  | (typeof CODEX_APPROVAL_POLICY_VALUES)[number]
  | typeof CODEX_RETIRED_APPROVAL_POLICY

/** `SandboxMode`'s complete upstream vocabulary. */
export const CODEX_SANDBOX_MODE_VALUES = [
  "read-only",
  "workspace-write",
  "danger-full-access",
] as const
export type CodexSandboxModeChoice =
  | typeof CODEX_SANDBOX_UNSET
  | (typeof CODEX_SANDBOX_MODE_VALUES)[number]

/** The five `granular` flags, in the order they are shown. */
export const CODEX_GRANULAR_KEYS = [
  "sandbox_approval",
  "rules",
  "skill_approval",
  "request_permissions",
  "mcp_elicitations",
] as const

export const CODEX_GRANULAR_DEFAULT: CodexGranularApproval = {
  sandbox_approval: true,
  rules: true,
  skill_approval: false,
  request_permissions: false,
  mcp_elicitations: true,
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
function parseWritableRootsText(text: string): string[] {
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
export function codexWorkspaceWriteApplies(
  mode: CodexSandboxModeChoice
): boolean {
  return mode === "workspace-write" || mode === CODEX_SANDBOX_UNSET
}

/**
 * Whether `sandbox_mode` can seed a session's starting mode. Not when
 * `default_permissions` shadows it: codex then resolves everything through
 * that profile, and so does the session's mode.
 *
 * This is the shadowing gate specifically, not a complete "will a mode be
 * seeded" predicate: an unshadowed but UNSET `sandbox_mode` seeds nothing
 * either. The unset case needs no gate here, because the copy this guards is
 * about what the selected mode does and the select already reads "not set".
 *
 * Every claim the panel makes about the seeded mode has to be gated on this.
 * `sandboxShadowedWarning` already explains the shadowing itself.
 */
export function codexSandboxSeedsMode(shadowed: boolean): boolean {
  return !shadowed
}

/** The draft slice the sandbox payload is derived from. */
export type CodexSandboxDraftFields = {
  codexApprovalPolicy: CodexApprovalPolicyChoice
  codexGranular: CodexGranularApproval
  codexSandboxMode: CodexSandboxModeChoice
  codexWritableRootsText: string
  codexNetworkAccess: boolean
  codexExcludeTmpdirEnvVar: boolean
  codexExcludeSlashTmp: boolean
}

/** The sandbox controls as they were read off disk, kept on the draft so a save
 * can send ONLY what the user actually moved. */
export type CodexSandboxBaseline = CodexSandboxDraftFields

/** Baseline snapshot to seed a fresh draft with. */
export function codexSandboxBaselineOf(
  fields: CodexSandboxDraftFields
): CodexSandboxBaseline {
  return { ...fields }
}

/** Build the save PATCH for the Codex sandbox / approval controls: only the
 * fields whose control actually moved relative to `codexSandboxBaseline`.
 * Exported for tests.
 *
 * A whole-group payload would be wrong here. The panel sends the raw
 * config.toml text alongside this patch and the backend applies the patch LAST,
 * so any of these keys the user hand-edited in the raw editor — a surface the
 * panel never parses back into its controls — would be reverted by the panel's
 * stale value for that key. A per-field patch touches nothing the user did not
 * touch, in either surface.
 *
 * Throws on a relative `writable_roots` entry (only when that field moved) so
 * the save surfaces it instead of writing a path that would silently resolve
 * inside `~/.codex`. */
export function buildCodexSandboxConfig(
  draft: CodexSandboxDraftFields & {
    codexSandboxBaseline: CodexSandboxBaseline
  }
): CodexSandboxStructuredConfig {
  const base = draft.codexSandboxBaseline
  const patch: CodexSandboxStructuredConfig = {}

  // Approval is one externally tagged key upstream, so its two representations
  // move together: send both (one nulled) whenever either side changed.
  const granular = draft.codexApprovalPolicy === "granular"
  const approvalChanged =
    draft.codexApprovalPolicy !== base.codexApprovalPolicy ||
    (granular &&
      JSON.stringify(draft.codexGranular) !==
        JSON.stringify(base.codexGranular))
  if (approvalChanged) {
    patch.approvalPolicy =
      granular || draft.codexApprovalPolicy === CODEX_SANDBOX_UNSET
        ? null
        : draft.codexApprovalPolicy
    patch.granular = granular ? draft.codexGranular : null
  }

  if (draft.codexSandboxMode !== base.codexSandboxMode) {
    patch.sandboxMode =
      draft.codexSandboxMode === CODEX_SANDBOX_UNSET
        ? null
        : draft.codexSandboxMode
  }

  // The workspace-write group is sent as-is even in the modes that ignore it:
  // codex only reads it under `workspace-write`, so a dormant value costs
  // nothing, while clearing it would destroy the user's roots/flags on a round
  // trip through read-only or full-access.
  const roots = parseWritableRootsText(draft.codexWritableRootsText)
  const baseRoots = parseWritableRootsText(base.codexWritableRootsText)
  if (JSON.stringify(roots) !== JSON.stringify(baseRoots)) {
    const relative = roots.find((root) => !isAbsoluteWritableRoot(root))
    if (relative) {
      // `.replace` also covers the no-translator path, where acpText returns
      // the fallback uninterpolated.
      throw new Error(
        acpText(
          "codex.sandboxRootsRelativeError",
          "Writable folders must be absolute paths: {path}",
          { path: relative }
        ).replace("{path}", relative)
      )
    }
    patch.writableRoots = roots
  }
  if (draft.codexNetworkAccess !== base.codexNetworkAccess) {
    patch.networkAccess = draft.codexNetworkAccess
  }
  if (draft.codexExcludeTmpdirEnvVar !== base.codexExcludeTmpdirEnvVar) {
    patch.excludeTmpdirEnvVar = draft.codexExcludeTmpdirEnvVar
  }
  if (draft.codexExcludeSlashTmp !== base.codexExcludeSlashTmp) {
    patch.excludeSlashTmp = draft.codexExcludeSlashTmp
  }

  return patch
}

/** The `codexSandbox` value a Codex save should carry, or `undefined` when no
 * control moved (so the field is omitted from the request entirely). */
export function codexSandboxSaveConfig(
  draft: CodexSandboxDraftFields & {
    codexSandboxBaseline: CodexSandboxBaseline
  }
): CodexSandboxStructuredConfig | undefined {
  const patch = buildCodexSandboxConfig(draft)
  return Object.keys(patch).length > 0 ? patch : undefined
}
