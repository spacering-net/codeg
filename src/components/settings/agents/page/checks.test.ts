import { describe, expect, it } from "vitest"

import type {
  AcpAgentInfo,
  AdapterInfo,
  AgentType,
  PreflightResult,
} from "@/lib/types"

import {
  buildAcpAdapterCheck,
  buildVersionCheck,
  getAgentChecks,
  ownCliCopy,
} from "./checks"
import { agentInfo } from "./test-fixtures"
import {
  canCheckLatestRelease,
  compareReleaseVersion,
  isOpenCodeV1Release,
  latestReleaseOffer,
} from "./versions"

function makeAgent(overrides: Partial<AcpAgentInfo>): AcpAgentInfo {
  return agentInfo({
    agent_type: "hermes",
    registry_version: "0.16.0",
    supports_custom_version: false,
    distribution_type: "uvx",
    installed_version: null,
    ...overrides,
  })
}

// `disabled` lives only on the frontend-synthesized fix variant, not on the
// backend FixAction member of the union — narrow before reading it.
function fixDisabled(fix: unknown): boolean {
  return (
    typeof fix === "object" &&
    fix !== null &&
    "disabled" in fix &&
    (fix as Record<string, unknown>).disabled === true
  )
}

describe("buildAcpAdapterCheck", () => {
  function makeAdapter(overrides: Partial<AdapterInfo> = {}): AdapterInfo {
    return {
      adapter_package: "zcode-acp-server@0.72.0",
      adapter_cmd: "zcode-acp-server",
      adapter_installed: true,
      native_cmd: "zcode",
      native_label: "ZCode CLI",
      native_path: "/opt/homebrew/bin/zcode",
      shared_config_dir: "~/.zcode",
      docs_url: "https://github.com/william0wang/zcode-acp",
      ...overrides,
    }
  }

  // Nothing for an agent whose registry command IS the vendor CLI, and nothing
  // before preflight resolves — the card must never appear speculatively.
  it("produces nothing for non-adapter agents or before preflight resolves", () => {
    expect(buildAcpAdapterCheck(null)).toBeNull()
    expect(buildAcpAdapterCheck(undefined)).toBeNull()
  })

  // warn, not fail: Version Status below already fails; this one explains.
  it("warns until both the bridge and the official CLI are there", () => {
    const missing = buildAcpAdapterCheck(makeAdapter({ native_path: null }))
    expect(missing?.check_id).toBe("acp_adapter")
    expect(missing?.status).toBe("warn")
    expect(missing?.message).toContain("Install and sign in")
    expect(
      buildAcpAdapterCheck(makeAdapter({ adapter_installed: false }))?.status
    ).toBe("warn")
    // Both there → pass, so its card starts folded.
    expect(buildAcpAdapterCheck(makeAdapter())?.status).toBe("pass")
  })

  // Exactly one action, and it never duplicates the Install button that lives
  // on the Version Status card directly below.
  it("offers only a docs link, never a second install button", () => {
    const check = buildAcpAdapterCheck(makeAdapter())
    expect(check?.fixes).toHaveLength(1)
    expect(check?.fixes[0].kind).toBe("open_url")
    expect(check?.fixes[0].payload).toContain("zcode-acp")
  })
})

describe("getAgentChecks adapter ordering", () => {
  // The explainer says what the bridge needs, and must be read BEFORE the
  // Version Status card that offers the bridge's Install.
  it("puts the adapter card first, then version, then backend checks", () => {
    const checks = getAgentChecks(
      makeAgent({
        agent_type: "zcode" as AgentType,
        distribution_type: "npx",
        is_acp_adapter: true,
        registry_version: "0.72.0",
        installed_version: null,
      }),
      {
        result: {
          agent_type: "zcode" as AgentType,
          agent_name: "ZCode",
          passed: true,
          checks: [
            {
              check_id: "node_available",
              label: "Node.js",
              status: "pass",
              message: "Node.js v22.0.0 available",
              fixes: [],
            },
          ],
          adapter: {
            adapter_package: "zcode-acp-server@0.72.0",
            adapter_cmd: "zcode-acp-server",
            adapter_installed: false,
            native_cmd: "zcode",
            native_label: "ZCode CLI",
            native_path: "/usr/local/bin/zcode",
            shared_config_dir: "~/.zcode",
            docs_url: "https://github.com/william0wang/zcode-acp",
          },
        },
      }
    )

    expect(checks.map((c) => c.check_id)).toEqual([
      "acp_adapter",
      "version_status",
      "node_available",
    ])
  })

  // A plain agent's list is byte-for-byte what it was before this feature.
  it("adds nothing for an agent with no adapter relation", () => {
    const checks = getAgentChecks(
      makeAgent({ distribution_type: "npx", installed_version: "1.0.0" }),
      {
        result: {
          agent_type: "gemini" as AgentType,
          agent_name: "Gemini CLI",
          passed: true,
          checks: [],
          adapter: null,
        },
      }
    )
    expect(checks.some((c) => c.check_id === "acp_adapter")).toBe(false)
  })
})

describe("Version Status of a native agent", () => {
  const claude = (overrides: Partial<AcpAgentInfo> = {}) =>
    makeAgent({
      agent_type: "claude_code" as AgentType,
      distribution_type: "native",
      registry_version: "2.1.354",
      supports_custom_version: true,
      installed_version: "2.1.354",
      ...overrides,
    })
  const kinds = (check: ReturnType<typeof buildVersionCheck>) =>
    check?.fixes.map((fix) => fix.kind)

  it("installs, upgrades and removes Codeg's copy like a package", () => {
    const missing = buildVersionCheck(claude({ installed_version: null }))
    expect(missing?.status).toBe("fail")
    expect(kinds(missing)).toEqual(["install_npx"])
    const behind = buildVersionCheck(claude({ installed_version: "2.1.300" }))
    expect(behind?.status).toBe("warn")
    expect(kinds(behind)).toEqual(["upgrade_npx", "uninstall_npx"])
    const current = buildVersionCheck(claude())
    expect(current?.status).toBe("pass")
    expect(kinds(current)).toEqual(["uninstall_npx"])
    expect(current?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])
  })

  it("offers its unreviewed latest release", () => {
    expect(canCheckLatestRelease(claude())).toBe(true)
    expect(latestReleaseOffer(claude(), { version: "2.1.360" })).toBe("2.1.360")
  })

  it("leaves the user's own copy alone, whatever its version", () => {
    const own = ownCliCopy({
      instance: "claude_code",
      launch: { type: "ready" },
      auth: "signed_in",
      install: { type: "idle" },
      source: { origin: "mine", path: "/opt/homebrew/bin/claude" },
      version: "2.1.300",
    })
    expect(own).toEqual({
      path: "/opt/homebrew/bin/claude",
      version: "2.1.300",
    })
    for (const installed of ["2.1.300", null]) {
      const card = getAgentChecks(
        claude({ installed_version: installed }),
        undefined,
        { version: "2.1.360" },
        own
      ).find((check) => check.check_id === "version_status")
      expect(card?.status).toBe("pass")
      expect(card?.message).toContain("Your own install")
      expect(card?.fixes).toEqual([])
      expect(card?.footerFixes).toBeUndefined()
    }
  })

  it("does not take Codeg's copy for the user's", () => {
    expect(ownCliCopy(null)).toBeNull()
    expect(
      ownCliCopy({
        instance: "claude_code",
        launch: { type: "ready" },
        auth: "signed_in",
        install: { type: "idle" },
        source: { origin: "codeg", path: "/data/runtimes/claude" },
      })
    ).toBeNull()
  })
})

describe("buildVersionCheck", () => {
  // A manually written definition has no registry behind it — its stored
  // version is user-typed — so the check must show the local side alone and
  // never manufacture an "upgrade available" against that noise.
  it("shows only the local version for a manually added custom agent", () => {
    const installed = buildVersionCheck(
      makeAgent({
        agent_type: "custom:goose" as AgentType,
        distribution_type: "npx",
        custom_source: "manual",
        registry_version: "0.0.0",
        installed_version: "1.44.0",
      })
    )
    expect(installed?.status).toBe("pass")
    // The manual pass message, not the generic "Already latest" (there is no
    // "latest" to be at). The mocked translator returns raw templates, so
    // assertions stay at the template level.
    expect(installed?.message).toContain("Installed")
    expect(installed?.message).not.toContain("Already latest")
    // The registry-comparison flow would have produced an upgrade hint here
    // (0.0.0 < 1.44.0 is "not latest" in the generic flow's terms).
    expect(installed?.fixes.some((fix) => fix.kind === "upgrade_npx")).toBe(
      false
    )
    expect(installed?.fixes.some((fix) => fix.kind === "uninstall_npx")).toBe(
      true
    )
  })

  it("still demands an install for a manual custom agent with no local version", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "custom:goose" as AgentType,
        distribution_type: "npx",
        custom_source: "manual",
        registry_version: "0.0.0",
        installed_version: null,
      })
    )
    expect(check?.status).toBe("fail")
    expect(check?.fixes.some((fix) => fix.kind === "install_npx")).toBe(true)
  })

  // A registry-added custom agent keeps the full recommended/local comparison —
  // its stored version is a real registry snapshot.
  it("keeps the recommended comparison for a registry-added custom agent", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "custom:goose" as AgentType,
        distribution_type: "npx",
        custom_source: "registry",
        registry_version: "2.0.0",
        installed_version: "1.0.0",
      })
    )
    expect(check?.status).toBe("warn")
    expect(check?.message).toContain("Upgrade available")
    expect(check?.fixes.some((fix) => fix.kind === "upgrade_npx")).toBe(true)
  })

  // Antigravity's CLI ships as one self-contained executable per release
  // target, so codeg installs it the way it installs OpenCode: the same
  // Version Status card, with Install / Upgrade / Uninstall, Custom install and
  // the unreviewed-latest offer. No Antigravity-specific copy is involved, and
  // none should become necessary — this test is the guard that the managed
  // install reaches the settings page at all.
  const antigravity = (installed: string | null) =>
    makeAgent({
      agent_type: "antigravity" as AgentType,
      registry_id: "antigravity-acp",
      name: "Google Antigravity",
      distribution_type: "binary",
      registry_version: "1.5.20",
      supports_custom_version: true,
      installed_version: installed,
    })

  it("offers Antigravity the managed install flow", () => {
    const missing = buildVersionCheck(antigravity(null))
    expect(missing?.status).toBe("fail")
    expect(missing?.message).toContain("Click Install")
    expect(missing?.fixes.map((fix) => fix.kind)).toEqual(["download_binary"])
    // Custom install rides along, because the pinned URL carries the version.
    expect(missing?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])

    const current = buildVersionCheck(antigravity("1.5.20"))
    expect(current?.status).toBe("pass")
    expect(current?.message).toContain("Already latest")
    expect(current?.fixes.map((fix) => fix.kind)).toEqual(["uninstall_binary"])

    const behind = buildVersionCheck(antigravity("1.5.19"))
    expect(behind?.status).toBe("warn")
    expect(behind?.message).toContain("Upgrade available")
    expect(behind?.fixes.some((fix) => fix.kind === "upgrade_binary")).toBe(
      true
    )
  })

  // codeg refuses OpenCode 1.x at launch, so an installed 1.x is a failure
  // that names the upgrade, not an optional "upgrade available".
  it("fails an installed OpenCode 1.x and offers the upgrade", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "open_code" as AgentType,
        registry_id: "opencode",
        distribution_type: "binary",
        registry_version: "2.2.0",
        installed_version: "1.19.3",
      })
    )
    expect(check?.status).toBe("fail")
    expect(check?.message).toContain("OpenCode 1.x is unsupported")
    expect(check?.fixes.map((fix) => fix.kind)).toEqual([
      "upgrade_binary",
      "uninstall_binary",
    ])
  })

  it("keeps the usual comparison for OpenCode 2 and preview builds", () => {
    const behind = buildVersionCheck(
      makeAgent({
        agent_type: "open_code" as AgentType,
        registry_id: "opencode",
        distribution_type: "binary",
        registry_version: "2.2.0",
        installed_version: "2.1.4",
      })
    )
    expect(behind?.status).toBe("warn")
    expect(behind?.message).toContain("Upgrade available")

    const current = buildVersionCheck(
      makeAgent({
        agent_type: "open_code" as AgentType,
        registry_id: "opencode",
        distribution_type: "binary",
        registry_version: "2.2.0",
        installed_version: "2.2.0",
      })
    )
    expect(current?.status).toBe("pass")
  })

  it("judges only OpenCode releases as 1.x", () => {
    expect(isOpenCodeV1Release("1.19.3")).toBe(true)
    expect(isOpenCodeV1Release(" 1.18.33 ")).toBe(true)
    expect(isOpenCodeV1Release("0.15.31")).toBe(true)
    expect(isOpenCodeV1Release("1.19.5-beta.1")).toBe(true)
    expect(isOpenCodeV1Release("2.0.0")).toBe(false)
    expect(isOpenCodeV1Release("2.2.0")).toBe(false)
    // Preview channels publish as 0.0.0-<tag> whatever the build's age.
    expect(isOpenCodeV1Release("0.0.0-dev-202609282300")).toBe(false)
    expect(isOpenCodeV1Release("1.19")).toBe(false)
    expect(isOpenCodeV1Release("local")).toBe(false)
  })

  // uv runtime not ready: a uvx agent (Hermes) must surface a blocked
  // version-status with the agent-install action DISABLED — the actual install
  // happens via the separate "Install uv" preflight action, not here.
  it("blocks the agent-install action for a uvx agent when uv isn't ready", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "hermes" as AgentType,
        distribution_type: "uvx",
        available: false,
      }),
      false // uvReady
    )

    expect(check?.status).toBe("warn")
    expect(check?.fixes).toHaveLength(1)
    expect(check?.fixes[0].kind).toBe("install_npx")
    expect(fixDisabled(check!.fixes[0])).toBe(true)
  })

  // A prepared package must stay removable even when uv is missing — uninstall
  // only clears the prepared marker and needs no uv.
  it("keeps Uninstall available for a prepared uvx agent when uv isn't ready", () => {
    const check = buildVersionCheck(
      makeAgent({
        distribution_type: "uvx",
        available: false,
        installed_version: "0.16.0",
      }),
      false // uvReady
    )

    expect(check?.status).toBe("warn")
    const installFix = check?.fixes.find((fix) => fix.kind === "install_npx")
    const uninstallFix = check?.fixes.find(
      (fix) => fix.kind === "uninstall_npx"
    )
    expect(installFix).toBeDefined()
    expect(fixDisabled(installFix!)).toBe(true)
    expect(uninstallFix).toBeDefined()
    expect(fixDisabled(uninstallFix!)).toBe(false)
  })

  // uv ready, package not yet prepared: the agent-install action is offered and
  // enabled (this is the prewarm step).
  it("offers an enabled install action for an uv-ready, not-installed uvx agent", () => {
    const check = buildVersionCheck(
      makeAgent({
        distribution_type: "uvx",
        available: true,
        installed_version: null,
      }),
      true // uvReady
    )

    expect(check?.status).toBe("fail")
    const installFix = check?.fixes.find((fix) => fix.kind === "install_npx")
    expect(installFix).toBeDefined()
    expect(fixDisabled(installFix!)).toBe(false)
  })

  // A uvx agent is never platform-unsupported (uvx runs everywhere) — even when
  // unavailable + uv treated ready (no preflight result), it must NOT produce
  // the dead-end platform-unsupported message.
  it("never shows platform-unsupported for a uvx agent", () => {
    const check = buildVersionCheck(
      makeAgent({ distribution_type: "uvx", available: false }),
      true // uvReady (optimistic, e.g. preflight not loaded)
    )

    expect(check?.fixes.length).toBeGreaterThan(0)
    expect(check?.message).not.toContain("does not support")
  })

  // An unavailable binary agent genuinely has no binary for this platform, so
  // the dead-end platform-unsupported state (no fixes) is correct there.
  it("keeps the no-fix platform-unsupported state for an unavailable binary agent", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "codex" as AgentType,
        distribution_type: "binary",
        available: false,
      })
    )

    expect(check?.status).toBe("fail")
    expect(check?.fixes).toHaveLength(0)
  })

  // An installed agent at the pin is the pass state: nothing to upgrade to.
  it("reads Already latest with no Upgrade for an agent at the pin", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "gemini" as AgentType,
        distribution_type: "npx",
        registry_version: "0.57.0",
        installed_version: "0.57.0",
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("Already latest")
    expect(check?.fixes.some((fix) => fix.kind === "upgrade_npx")).toBe(false)
  })

  // Cursor publishes several builds a day under one date. A pin that moves to
  // a later build of the same day must still reach installs of the earlier
  // one: connect launches whatever build is cached and never downloads, so
  // Upgrade here is the only way the pinned build arrives.
  const cursor = (installed: string) =>
    makeAgent({
      agent_type: "cursor" as AgentType,
      distribution_type: "binary",
      registry_version: "2026.10.14-941492e",
      installed_version: installed,
    })

  it("offers the pinned build to an install of another build of that day", () => {
    const check = buildVersionCheck(cursor("2026.10.14-0f9edde"))
    expect(check?.status).toBe("warn")
    expect(check?.message).toContain("Upgrade available")
    expect(check?.fixes.some((fix) => fix.kind === "upgrade_binary")).toBe(true)
  })

  it("reads Already latest for the pinned build itself", () => {
    for (const installed of [
      "2026.10.14-941492e",
      // The raw first line of a system install's `--version`.
      "cursor-agent 2026.10.14-941492e",
    ]) {
      const check = buildVersionCheck(cursor(installed))
      expect(check?.status).toBe("pass")
      expect(check?.message).toContain("Already latest")
    }
  })

  it("keeps ordering builds of different days by date", () => {
    const behind = buildVersionCheck(cursor("2026.10.01-14929f9"))
    expect(behind?.message).toContain("Upgrade available")
    const ahead = buildVersionCheck(cursor("2026.10.15-1234567"))
    expect(ahead?.status).toBe("pass")
    expect(ahead?.message).toContain("Already latest")
  })

  // Only a suffix on both sides names two builds: a probe that reports build
  // metadata the pin does not carry is not evidence of a different build.
  it("does not read a suffix on one side alone as another build", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "gemini" as AgentType,
        distribution_type: "npx",
        registry_version: "0.57.0",
        installed_version: "0.57.0+e5f1a2c",
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("Already latest")
  })
})

describe("compareReleaseVersion", () => {
  // The same cases as `is_strictly_newer` in acp/latest_release.rs: the
  // backend decides which version to offer, and this decides whether the
  // installed version already reaches it, so the two must agree.
  const newer = (a: string, b: string) => compareReleaseVersion(a, b) > 0

  it("orders semver by precedence", () => {
    expect(newer("1.0.44", "1.0.41")).toBe(true)
    expect(newer("0.61.0", "0.60.0")).toBe(true)
    expect(newer("2.0.0", "1.99.99")).toBe(true)
    expect(compareReleaseVersion("1.0.41", "1.0.41")).toBe(0)
    expect(newer("1.0.40", "1.0.41")).toBe(false)
    // Prereleases sort below their release, above the one before.
    expect(newer("0.85.0-rc.1", "0.85.0")).toBe(false)
    expect(newer("0.85.0", "0.85.0-rc.1")).toBe(true)
    expect(newer("0.85.0-rc.1", "0.84.0")).toBe(true)
    expect(newer("0.85.0-rc.2", "0.85.0-rc.1")).toBe(true)
    expect(newer("1.0.0-rc.10", "1.0.0-rc.9")).toBe(true)
    expect(newer("1.0.0-beta", "1.0.0-alpha.1")).toBe(true)
    expect(newer("1.0.0-alpha.1", "1.0.0-alpha")).toBe(true)
    // Build metadata carries no precedence.
    expect(compareReleaseVersion("1.0.0+build.2", "1.0.0+build.1")).toBe(0)
    // A leading `v` on either side.
    expect(newer("v1.19.0", "1.18.33")).toBe(true)
    expect(compareReleaseVersion("1.18.33", "v1.18.33")).toBe(0)
  })

  it("orders calendar versions by their numbers, ignoring suffixes", () => {
    // Leading zeros are not semver, so these take the numeric path.
    expect(newer("2026.10.03-abcdef1", "2026.09.26-dd393fe")).toBe(true)
    expect(newer("2026.09.26-dd393fe", "2026.10.03-abcdef1")).toBe(false)
    // Same numbers, different hash: a tie, not newer.
    expect(
      compareReleaseVersion("2026.09.26-aaaaaaa", "2026.09.26-dd393fe")
    ).toBe(0)
    expect(newer("2026.9.7", "2026.9.6")).toBe(true)
    expect(newer("1.2.1.1", "1.2.1")).toBe(true)
    expect(compareReleaseVersion("1.2.1", "1.2.1.0")).toBe(0)
  })
})

describe("unreviewed latest release in Version Status", () => {
  const release = { version: "0.61.0" }
  const gemini = (overrides: Partial<AcpAgentInfo> = {}) =>
    makeAgent({
      agent_type: "gemini" as AgentType,
      distribution_type: "npx",
      registry_version: "0.60.0",
      supports_custom_version: true,
      installed_version: "0.60.0",
      ...overrides,
    })
  const footerKinds = (agent: AcpAgentInfo) =>
    buildVersionCheck(agent, true, release)?.footerFixes?.map((fix) => fix.kind)

  it("is only looked up where Custom install could follow", () => {
    expect(canCheckLatestRelease(gemini())).toBe(true)
    expect(
      canCheckLatestRelease(
        gemini({
          agent_type: "open_code" as AgentType,
          distribution_type: "binary",
        })
      )
    ).toBe(true)
    // Custom install cannot fetch another version of these.
    expect(canCheckLatestRelease(gemini({ distribution_type: "uvx" }))).toBe(
      false
    )
    expect(
      canCheckLatestRelease(gemini({ supports_custom_version: false }))
    ).toBe(false)
    expect(canCheckLatestRelease(gemini({ available: false }))).toBe(false)
    // Nothing to be newer than.
    expect(
      canCheckLatestRelease(
        gemini({
          agent_type: "custom:goose" as AgentType,
          custom_source: "manual",
        })
      )
    ).toBe(false)
    expect(canCheckLatestRelease(gemini({ registry_version: null }))).toBe(
      false
    )
    // A registry-added custom agent has a real recommended version.
    expect(
      canCheckLatestRelease(
        gemini({
          agent_type: "custom:goose" as AgentType,
          custom_source: "registry",
        })
      )
    ).toBe(true)
  })

  it("offers the release until the installed version reaches it", () => {
    expect(latestReleaseOffer(gemini(), release)).toBe("0.61.0")
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.60.5" }), release)
    ).toBe("0.61.0")
    // A prerelease of the offered version is still below it.
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.61.0-rc.1" }), release)
    ).toBe("0.61.0")
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.61.0" }), release)
    ).toBeNull()
    expect(
      latestReleaseOffer(gemini({ installed_version: "0.62.0" }), release)
    ).toBeNull()
    // Not installed, or installed but unreadable: installing it is exactly
    // what either needs.
    expect(
      latestReleaseOffer(gemini({ installed_version: null }), release)
    ).toBe("0.61.0")
    expect(
      latestReleaseOffer(gemini({ installed_version: "unknown" }), release)
    ).toBe("0.61.0")
    expect(latestReleaseOffer(gemini(), null)).toBeNull()
  })

  it("shares the bottom row with Custom install and never changes the status", () => {
    // At the recommended version: still a pass, but no longer "Already
    // latest" beside an offer of something newer.
    const atPin = buildVersionCheck(gemini(), true, release)
    expect(atPin?.status).toBe("pass")
    expect(atPin?.message).toContain("A newer, unreviewed release is available")
    expect(atPin?.message).not.toContain("Already latest")
    expect(atPin?.fixes.map((fix) => fix.kind)).toEqual(["uninstall_npx"])
    expect(atPin?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "upgrade_latest",
      "custom_install",
    ])
    expect(atPin?.footerFixes?.[0].payload).toBe("0.61.0")

    // Past the pin but short of the release: the same pass state.
    const ahead = buildVersionCheck(
      gemini({ installed_version: "0.60.5" }),
      true,
      release
    )
    expect(ahead?.status).toBe("pass")
    expect(ahead?.message).toContain("A newer, unreviewed release is available")
    expect(footerKinds(gemini({ installed_version: "0.60.5" }))).toEqual([
      "upgrade_latest",
      "custom_install",
    ])

    // Below the pin: the upgrade to the recommended version stays the
    // primary action, and the card stays a warning.
    const behind = buildVersionCheck(
      gemini({ installed_version: "0.59.0" }),
      true,
      release
    )
    expect(behind?.status).toBe("warn")
    expect(behind?.message).toContain("Upgrade available")
    expect(behind?.fixes.map((fix) => fix.kind)).toEqual([
      "upgrade_npx",
      "uninstall_npx",
    ])
    expect(behind?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "upgrade_latest",
      "custom_install",
    ])

    // Unreadable local version: still the warning it was.
    const unreadable = buildVersionCheck(
      gemini({ installed_version: "unknown" }),
      true,
      release
    )
    expect(unreadable?.status).toBe("warn")
    expect(unreadable?.message).toContain("Local version not comparable")
    expect(unreadable?.footerFixes?.[0].kind).toBe("upgrade_latest")

    // Not installed: offered beside Custom install, Install stays primary.
    const missing = buildVersionCheck(
      gemini({ installed_version: null }),
      true,
      release
    )
    expect(missing?.status).toBe("fail")
    expect(missing?.fixes.map((fix) => fix.kind)).toEqual(["install_npx"])
    expect(missing?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "upgrade_latest",
      "custom_install",
    ])
  })

  it("is not offered once installed, nor where it does not apply", () => {
    // Already at the release.
    const reached = buildVersionCheck(
      gemini({ installed_version: "0.61.0" }),
      true,
      release
    )
    expect(reached?.status).toBe("pass")
    expect(reached?.message).toContain("Already latest")
    expect(reached?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])
    // No release found this visit.
    const none = buildVersionCheck(gemini(), true, null)
    expect(none?.message).toContain("Already latest")
    expect(none?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])
    // A manual definition has no recommended version to be newer than.
    expect(
      footerKinds(
        gemini({
          agent_type: "custom:goose" as AgentType,
          custom_source: "manual",
        })
      )
    ).toEqual(["custom_install"])
    // No Custom install, no offer either.
    expect(footerKinds(gemini({ supports_custom_version: false }))).toEqual([])
    expect(footerKinds(gemini({ distribution_type: "uvx" }))).not.toContain(
      "upgrade_latest"
    )
    // Platform unsupported keeps its action-free dead end.
    const unsupported = buildVersionCheck(
      gemini({
        agent_type: "open_code" as AgentType,
        distribution_type: "binary",
        available: false,
      }),
      true,
      release
    )
    expect(unsupported?.fixes).toEqual([])
    expect(unsupported?.footerFixes).toBeUndefined()
  })

  // `hasComparableVersion` lets anything with a digit and a dot through, so a
  // CLI that printed a diagnostic instead of its version lands in the
  // compare-to-pin branches. Pinned so a change there is a deliberate one:
  // the numbers read out of it put it past the pin but below the release,
  // which offers an install over a version codeg cannot read anyway.
  it("treats a diagnostic-looking local version as below the release", () => {
    const check = buildVersionCheck(
      gemini({ installed_version: "error: 1.2 failed" }),
      true,
      release
    )
    expect(check?.status).toBe("pass")
    expect(check?.footerFixes?.[0].kind).toBe("upgrade_latest")
  })

  it("reaches the Version Status card through getAgentChecks", () => {
    const versionCard = (latest?: { version: string } | null) =>
      getAgentChecks(gemini(), undefined, latest).find(
        (check) => check.check_id === "version_status"
      )
    expect(versionCard(release)?.footerFixes?.[0].kind).toBe("upgrade_latest")
    expect(versionCard()?.footerFixes?.map((fix) => fix.kind)).toEqual([
      "custom_install",
    ])
  })

  // A system agent (Kiro CLI) is installed and updated by its own installer:
  // the card reports what was found and never offers install/upgrade/
  // uninstall, which the backend would refuse.
  it("reports a found system agent without any install action", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "kiro" as AgentType,
        distribution_type: "system",
        registry_version: null,
        installed_version: "2.24.1",
        install_url: "https://kiro.dev/docs/getting-started/installation/",
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("own installer")
    expect(check?.fixes).toEqual([])
  })

  // With a vendor updater, the found install gets an Upgrade that runs it —
  // still no install, uninstall or custom version.
  it("offers the vendor updater as Upgrade when the agent has one", () => {
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "kiro" as AgentType,
        distribution_type: "system",
        registry_version: null,
        installed_version: "2.24.1",
        supports_self_update: true,
      })
    )
    expect(check?.status).toBe("pass")
    expect(check?.message).toContain("its own updater")
    expect(check?.fixes.map((fix) => fix.kind)).toEqual(["upgrade_system"])
  })

  it("points a missing system agent at its install guide", () => {
    const url = "https://kiro.dev/docs/getting-started/installation/"
    const check = buildVersionCheck(
      makeAgent({
        agent_type: "kiro" as AgentType,
        distribution_type: "system",
        registry_version: null,
        installed_version: null,
        install_url: url,
      })
    )
    expect(check?.status).toBe("fail")
    expect(check?.fixes).toHaveLength(1)
    expect(check?.fixes[0]).toMatchObject({ kind: "open_url", payload: url })
  })
})

describe("getAgentChecks for a system agent", () => {
  const url = "https://kiro.dev/docs/getting-started/installation/"
  const kiro = (installed_version: string | null) =>
    makeAgent({
      agent_type: "kiro" as AgentType,
      distribution_type: "system",
      registry_version: null,
      installed_version,
      install_url: url,
      supports_self_update: true,
    })
  const preflight = (status: "pass" | "fail"): { result: PreflightResult } => ({
    result: {
      agent_type: "kiro" as AgentType,
      agent_name: "Kiro CLI",
      passed: status === "pass",
      checks: [
        {
          check_id: "system_cli",
          label: "kiro-cli",
          status,
          message: "",
          fixes: [],
        },
      ],
      adapter: null,
    },
  })
  const versionCard = (checks: ReturnType<typeof getAgentChecks>) =>
    checks.find((c) => c.check_id === "version_status")

  // The preflight resolves the binary a launch runs; `--version` coming back
  // empty (a probe that timed out right after an update) does not make the
  // CLI missing, and Upgrade stays on offer.
  it("keeps a found CLI installed when its version could not be read", () => {
    const card = versionCard(getAgentChecks(kiro(null), preflight("pass")))
    expect(card?.status).toBe("pass")
    expect(card?.message).toContain("its own updater")
    expect(card?.fixes.map((fix) => fix.kind)).toEqual(["upgrade_system"])
  })

  // A version left over from before the CLI was removed must not offer an
  // Upgrade the backend can only refuse.
  it("reports a CLI the preflight could not find as missing", () => {
    const card = versionCard(getAgentChecks(kiro("2.24.1"), preflight("fail")))
    expect(card?.status).toBe("fail")
    expect(card?.fixes).toEqual([
      expect.objectContaining({ kind: "open_url", payload: url }),
    ])
  })

  it("goes by the version until the preflight has answered", () => {
    expect(versionCard(getAgentChecks(kiro("2.24.1"), undefined))?.status).toBe(
      "pass"
    )
    expect(versionCard(getAgentChecks(kiro(null), undefined))?.status).toBe(
      "fail"
    )
  })
})

describe("getAgentChecks uv gating", () => {
  const uvMissingPreflight: { result: PreflightResult } = {
    result: {
      agent_type: "hermes" as AgentType,
      agent_name: "Hermes Agent",
      passed: false,
      checks: [
        {
          check_id: "uv_available",
          label: "uv",
          status: "fail",
          message: "uv is not installed",
          fixes: [{ label: "Install uv", kind: "install_uv", payload: "" }],
        },
      ],
      adapter: null,
    },
  }

  // When uv is confirmed missing, the version-status install is blocked AND the
  // actionable "Install uv" fix is present in the same result — never a dead end.
  it("pairs the blocked install with an Install-uv fix when uv is missing", () => {
    const checks = getAgentChecks(
      makeAgent({ distribution_type: "uvx", available: false }),
      uvMissingPreflight
    )

    const versionCheck = checks.find((c) => c.check_id === "version_status")
    expect(versionCheck?.status).toBe("warn")
    expect(fixDisabled(versionCheck!.fixes[0])).toBe(true)

    const hasInstallUv = checks.some((c) =>
      c.fixes.some((fix) => fix.kind === "install_uv")
    )
    expect(hasInstallUv).toBe(true)
  })

  // With no preflight result yet (or an errored one), don't block: that would
  // disable install while the Install-uv button is absent. Show an actionable
  // install instead.
  it("does not block (no dead end) when there is no preflight result", () => {
    const checks = getAgentChecks(
      makeAgent({
        distribution_type: "uvx",
        available: false,
        installed_version: null,
      }),
      undefined
    )

    const versionCheck = checks.find((c) => c.check_id === "version_status")
    expect(versionCheck?.fixes.length).toBeGreaterThan(0)
    const installFix = versionCheck?.fixes.find(
      (fix) => fix.kind === "install_npx"
    )
    expect(installFix).toBeDefined()
    expect(fixDisabled(installFix!)).toBe(false)
  })
})
