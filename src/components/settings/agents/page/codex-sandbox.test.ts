import { describe, expect, it } from "vitest"

import type { CodexSandboxSettings } from "@/lib/types"

import {
  codexApprovalChange,
  codexSandboxModeChange,
  codexSandboxOf,
  codexWorkspaceSwitchChange,
  codexWorkspaceWriteApplies,
  codexWritableRootsChange,
  firstRelativeWritableRoot,
  parseWritableRootsText,
} from "./codex-sandbox"

const held = (more: Partial<CodexSandboxSettings> = {}) => ({
  ...codexSandboxOf(null),
  ...more,
})
const GRANULAR = {
  sandbox_approval: false,
  rules: true,
  skill_approval: true,
  request_permissions: false,
  mcp_elicitations: true,
}

// The patch names only what moved: whatever else config.toml has, typed by
// hand there, stays.
describe("changes of Codex's sandbox and approval settings", () => {
  it("moves the two forms of the approval policy as one", () => {
    expect(codexApprovalChange(held(), "never")).toEqual({
      patch: { approvalPolicy: "never", granular: null },
      shown: held({ approval_policy: "never" }),
    })
    const granular = codexApprovalChange(
      held({ approval_policy: "never" }),
      "granular"
    )
    expect(granular.patch.approvalPolicy).toBeNull()
    expect(granular.patch.granular).toMatchObject({
      sandbox_approval: true,
      rules: true,
      mcp_elicitations: true,
    })
    expect(granular.shown.approval_policy).toBeNull()
    expect(granular.shown.granular).toEqual(granular.patch.granular)
  })

  it("keeps the switches a granular policy has, and takes both forms out", () => {
    const now = held({ granular: GRANULAR })
    expect(codexApprovalChange(now, "granular").patch.granular).toEqual(
      GRANULAR
    )
    const flipped = { ...GRANULAR, rules: false }
    expect(
      codexApprovalChange(now, "granular", flipped).patch.granular
    ).toEqual(flipped)
    expect(codexApprovalChange(now, "")).toEqual({
      patch: { approvalPolicy: null, granular: null },
      shown: held(),
    })
  })

  it("sends the mode alone, and removes the key when it isn't set", () => {
    const now = held({
      workspace_write: {
        writable_roots: ["/srv"],
        network_access: true,
        exclude_tmpdir_env_var: false,
        exclude_slash_tmp: false,
      },
    })
    expect(codexSandboxModeChange(now, "read-only")).toEqual({
      patch: { sandboxMode: "read-only" },
      shown: { ...now, sandbox_mode: "read-only" },
    })
    expect(codexSandboxModeChange(now, "").patch).toEqual({ sandboxMode: null })
  })

  it("sends one switch of the workspace settings without its siblings", () => {
    const { patch, shown } = codexWorkspaceSwitchChange(
      held(),
      "network_access",
      true
    )
    expect(patch).toEqual({ networkAccess: true })
    expect(shown.workspace_write).toEqual({
      ...held().workspace_write,
      network_access: true,
    })
  })

  it("sends the folders a line each, without the blank ones", () => {
    const { patch, shown } = codexWritableRootsChange(
      held(),
      " /srv/cache \r\n\n/Users/me/shared"
    )
    expect(patch).toEqual({ writableRoots: ["/srv/cache", "/Users/me/shared"] })
    expect(shown.workspace_write.writable_roots).toEqual([
      "/srv/cache",
      "/Users/me/shared",
    ])
  })
})

describe("folders Codex may write in", () => {
  it("names the first that isn't absolute, in either system's spelling", () => {
    expect(
      firstRelativeWritableRoot("/srv\nC:\\work\nD:/data\n\\\\host\\share")
    ).toBeNull()
    expect(firstRelativeWritableRoot("/srv\ndocs\n../up")).toBe("docs")
    expect(firstRelativeWritableRoot("~/docs")).toBe("~/docs")
    expect(parseWritableRootsText(" \n\n")).toEqual([])
  })

  it("matter while the mode is workspace-write, or isn't set", () => {
    expect(codexWorkspaceWriteApplies(null)).toBe(true)
    expect(codexWorkspaceWriteApplies("workspace-write")).toBe(true)
    expect(codexWorkspaceWriteApplies("read-only")).toBe(false)
    expect(codexWorkspaceWriteApplies("danger-full-access")).toBe(false)
  })
})
