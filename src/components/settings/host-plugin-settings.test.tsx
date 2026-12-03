import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import enMessages from "@/i18n/messages/en.json"
import type { Transport } from "@/lib/transport"

interface MockTransport extends Omit<Transport, "call" | "subscribe"> {
  id: string
  call: Transport["call"] & ReturnType<typeof vi.fn>
  subscribe: Transport["subscribe"] & ReturnType<typeof vi.fn>
}

function createMockTransport(id: string): MockTransport {
  return {
    id,
    isDesktop: () => false,
    call: vi.fn() as MockTransport["call"],
    subscribe: vi.fn(async () => () => {}) as MockTransport["subscribe"],
  }
}

const transportHarness = vi.hoisted(() => ({
  current: null as Transport | null,
  activeRemoteId: null as number | null,
  listeners: new Set<() => void>(),
  switchTransport(next: Transport, remoteId: number | null = null) {
    this.current = next
    this.activeRemoteId = remoteId
    for (const listener of [...this.listeners]) {
      listener()
    }
  },
}))

vi.mock("@/lib/transport", () => ({
  getTransport: () => {
    if (!transportHarness.current) {
      throw new Error("no mock transport configured")
    }
    return transportHarness.current
  },
  getActiveRemoteConnectionId: () => transportHarness.activeRemoteId,
  onActiveTransportChange: (listener: () => void) => {
    transportHarness.listeners.add(listener)
    return () => {
      transportHarness.listeners.delete(listener)
    }
  },
}))

import {
  __resetHostScopeForTests,
  type InstalledPlugin,
  type PluginInstallPreview,
} from "@/lib/host-plugins"
import { HostPluginSettings, InstallReview } from "./host-plugin-settings"

function createDeferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function renderWithIntl(ui: React.ReactElement) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      {ui}
    </NextIntlClientProvider>
  )
}

function makePreview(
  overrides: Partial<PluginInstallPreview> = {}
): PluginInstallPreview {
  return {
    ticket: "ticket-123",
    manifest: {
      id: "acme.sample",
      name: "Sample Plugin",
      version: "1.2.3",
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
      },
    },
    source: {
      type: "npm",
      package: "@acme/sample",
      version: "1.2.3",
      registry: "npm",
    },
    ...overrides,
  }
}

describe("HostPluginSettings", () => {
  beforeEach(() => {
    window.localStorage?.clear?.()
    transportHarness.listeners.clear()
    transportHarness.current = null
    transportHarness.activeRemoteId = null
    window.history.replaceState({}, "", "/")
    __resetHostScopeForTests()
  })

  it("aborts a pending local manifest file import with StaleHostError when host switches before file.text() resolves", async () => {
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    transportA.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return []
      return []
    })
    transportB.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return []
      return []
    })
    transportHarness.current = transportA

    const { container } = renderWithIntl(<HostPluginSettings />)
    await waitFor(() => {
      expect(screen.getByText("No plugins installed.")).toBeVisible()
    })

    const fileRead = createDeferred<string>()
    const manifestFile = new File(["{}"], "codeg-plugin.json", {
      type: "application/json",
    })
    Object.defineProperty(manifestFile, "text", {
      value: () => fileRead.promise,
    })

    const fileInput =
      container.querySelector<HTMLInputElement>('input[type="file"]')
    expect(fileInput).not.toBeNull()

    fireEvent.change(fileInput!, { target: { files: [manifestFile] } })

    // Switch host A -> B while file.text() is still pending.
    act(() => {
      transportHarness.switchTransport(transportB, 3)
    })

    await act(async () => {
      fileRead.resolve('{"id":"acme.late","name":"Late","version":"1.0.0"}')
      await fileRead.promise
    })

    // Neither Host A nor Host B may receive host_plugins_apply!
    expect(transportA.call).not.toHaveBeenCalledWith(
      "host_plugins_apply",
      expect.anything()
    )
    expect(transportB.call).not.toHaveBeenCalledWith(
      "host_plugins_apply",
      expect.anything()
    )

    // User is notified that the action was cancelled due to host switch.
    await waitFor(() => {
      expect(screen.getByRole("alert")).toHaveTextContent(
        enMessages.HostPlugins.hostChangedAborted
      )
    })
  })

  it("automatically closes an open InstallReview dialog and clears its ticket when the host switches", async () => {
    const user = userEvent.setup()
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")

    transportA.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return []
      if (cmd === "host_plugins_preview_install") {
        return makePreview({
          ticket: "ticket-host-a",
          capabilities: {
            riskLevel: "elevated",
            hasServerRuntime: true,
            hasClientUi: false,
            serverMethods: ["notes.list"],
            lifecycleHooks: [{ event: "session.beforeTurn", blocking: true }],
            writableFilePanels: ["notes"],
            modelTools: ["search_notes"],
            acpProviders: [],
            servicesProvided: [],
            servicesRequired: [],
          },
        })
      }
      return []
    })
    transportB.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return []
      return []
    })
    transportHarness.current = transportA

    renderWithIntl(<HostPluginSettings />)
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Add Plugin" })).toBeEnabled()
    })

    await user.click(screen.getByRole("button", { name: "Add Plugin" }))
    await user.type(
      screen.getByPlaceholderText("owner/repo, @scope/package"),
      "@acme/sample"
    )
    await user.click(
      screen.getByRole("button", { name: "Review installation" })
    )

    // InstallReview is open with Host A's preview.
    await waitFor(() => {
      expect(
        screen.getByRole("region", { name: "Review installation" })
      ).toBeVisible()
    })
    expect(screen.getByText("Elevated risk")).toBeVisible()

    // Switch host A -> B: InstallReview dialog must immediately close & clear ticket.
    act(() => {
      transportHarness.switchTransport(transportB, 7)
    })

    await waitFor(() => {
      expect(
        screen.queryByRole("region", { name: "Review installation" })
      ).toBeNull()
    })
    expect(transportB.call).not.toHaveBeenCalledWith(
      "host_plugins_confirm_install",
      expect.anything()
    )
  })

  it("renders capability risk badges and chips on installed plugin cards", async () => {
    const transportA = createMockTransport("A")
    const installed: InstalledPlugin[] = [
      {
        enabled: true,
        manifest: {
          id: "acme.native-agent",
          name: "Native Agent",
          version: "2.0.0",
          contributes: { workspacePanels: [], commands: [], hooks: [] },
        },
        capabilities: {
          riskLevel: "native",
          hasServerRuntime: true,
          hasClientUi: false,
          serverMethods: ["agent.status"],
          lifecycleHooks: [{ event: "session.beforeTurn", blocking: true }],
          writableFilePanels: [],
          modelTools: ["run_linter"],
          acpProviders: [
            {
              id: "acme-cli",
              name: "Acme CLI",
              distribution: "binary",
              specSummary: "/usr/local/bin/acme-acp",
              args: ["--stdio"],
              envKeys: ["ACME_API_KEY"],
            },
          ],
          servicesProvided: [],
          servicesRequired: [],
        },
      },
    ]
    transportA.call.mockResolvedValue(installed)
    transportHarness.current = transportA

    renderWithIntl(<HostPluginSettings />)
    await waitFor(() => {
      expect(screen.getByText("Native Agent")).toBeVisible()
    })

    expect(screen.getByText("Native execution")).toBeVisible()
    expect(screen.getByText(/ACP providers: Acme CLI/)).toBeVisible()
    expect(screen.getByText(/session\.beforeTurn · Blocking/)).toBeVisible()
    expect(screen.getByText(/Model tools: run_linter/)).toBeVisible()
  })

  it("shows updatedServerDisabled notice when an update disables a plugin and closes settingsPanel on host switch", async () => {
    const user = userEvent.setup()
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    const installed: InstalledPlugin[] = [
      {
        enabled: true,
        source: { type: "directory", path: "/plugins/inspector" },
        manifest: {
          apiVersion: 2,
          id: "codeg.workspace-inspector",
          name: "Workspace Inspector",
          version: "1.0.0",
          server: { entry: "inspector.mjs", methods: ["describe"] },
          client: { entry: "inspector.html" },
          contributes: {
            workspacePanels: [],
            commands: [],
            hooks: [],
            settingsPanel: {
              id: "about",
              title: "About Workspace Inspector",
            },
          },
        },
      },
    ]

    transportA.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return installed
      if (cmd === "host_plugins_client_html") return "<p>settings-ui</p>"
      if (cmd === "host_plugins_update") {
        return { updated: true, version: "1.1.0", disabledForUpdate: true }
      }
      return []
    })
    transportB.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return []
      return []
    })
    transportHarness.current = transportA

    renderWithIntl(<HostPluginSettings />)
    const settingsBtn = await screen.findByRole("button", {
      name: "About Workspace Inspector",
    })
    await user.click(settingsBtn)
    const dialog = await screen.findByRole("dialog")
    await waitFor(() => {
      expect(
        within(dialog).getByTitle("About Workspace Inspector")
      ).toBeVisible()
    })

    // Switching hosts must close the plugin settings dialog immediately.
    act(() => {
      transportHarness.switchTransport(transportB, 14)
    })
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull()
    })

    // Switch back to Host A and trigger update -> displays disabledForUpdate notice.
    act(() => {
      transportHarness.switchTransport(transportA, null)
    })
    const updateBtn = await screen.findByRole("button", {
      name: "Update Workspace Inspector",
    })
    await user.click(updateBtn)
    await waitFor(() => {
      expect(screen.getByRole("status")).toHaveTextContent(
        "Workspace Inspector was updated to 1.1.0 and disabled."
      )
    })
  })

  it("opens pluginDetail and activationPanel surfaces from Settings and withdraws them on host switch", async () => {
    const user = userEvent.setup()
    const transportA = createMockTransport("A")
    const transportB = createMockTransport("B")
    const installed: InstalledPlugin[] = [
      {
        enabled: true,
        source: { type: "directory", path: "/plugins/inspector" },
        manifest: {
          apiVersion: 2,
          id: "codeg.workspace-inspector",
          name: "Workspace Inspector",
          version: "1.0.0",
          client: { entry: "inspector.html" },
          contributes: {
            workspacePanels: [],
            commands: [],
            hooks: [],
            pluginDetail: { id: "details", title: "Inspector Details" },
            activationPanel: { id: "setup", title: "Inspector Setup" },
          },
        },
      },
    ]

    transportA.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return installed
      if (cmd === "host_plugins_client_html") return "<p>surface-ui</p>"
      return []
    })
    transportB.call.mockImplementation(async (cmd: string) => {
      if (cmd === "host_plugins_list") return []
      return []
    })
    transportHarness.current = transportA

    renderWithIntl(<HostPluginSettings />)

    await user.click(
      await screen.findByRole("button", { name: "Inspector Details" })
    )
    let dialog = await screen.findByRole("dialog")
    expect(dialog).toHaveTextContent("Plugin details")
    await waitFor(() => {
      expect(within(dialog).getByTitle("Inspector Details")).toBeVisible()
    })

    await user.keyboard("{Escape}")
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull()
    })

    await user.click(screen.getByRole("button", { name: "Inspector Setup" }))
    dialog = await screen.findByRole("dialog")
    expect(dialog).toHaveTextContent("Activation guide")
    await waitFor(() => {
      expect(within(dialog).getByTitle("Inspector Setup")).toBeVisible()
    })

    act(() => {
      transportHarness.switchTransport(transportB, 22)
    })
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull()
    })
  })
})

describe("InstallReview capability summaries", () => {
  it("renders standard risk defaults when capabilities are omitted or declarative-only", () => {
    renderWithIntl(
      <InstallReview
        preview={makePreview({ capabilities: undefined })}
        busy={false}
        onBack={vi.fn()}
        onConfirm={vi.fn()}
      />
    )

    expect(screen.getByText("Standard")).toBeVisible()
    expect(
      screen.getByText("Declarative manifest contributions only.")
    ).toBeVisible()
    expect(screen.queryByText("Native process execution")).toBeNull()
    expect(screen.queryByText("Elevated host capabilities")).toBeNull()
  })

  it("renders elevated capabilities including blocking vs read-only hooks, writable file panels, model tools, and services", () => {
    renderWithIntl(
      <InstallReview
        preview={makePreview({
          capabilities: {
            riskLevel: "elevated",
            hasServerRuntime: true,
            hasClientUi: true,
            serverMethods: ["review.run", "review.stats"],
            lifecycleHooks: [
              { event: "session.beforeSend", blocking: true },
              { event: "session.turnCompleted", blocking: false },
            ],
            writableFilePanels: ["scratchpad", "notes-editor"],
            modelTools: ["lint_workspace", "format_patch"],
            acpProviders: [],
            servicesProvided: ["acme.review.v1"],
            servicesRequired: ["core.git.v1"],
          },
        })}
        busy={false}
        onBack={vi.fn()}
        onConfirm={vi.fn()}
      />
    )

    expect(screen.getByText("Elevated risk")).toBeVisible()
    expect(screen.getByText("Elevated host capabilities")).toBeVisible()
    expect(screen.getByText("Server runtime")).toBeVisible()
    expect(screen.getByText("Client UI")).toBeVisible()
    expect(screen.getByText("review.run")).toBeVisible()
    expect(screen.getByText("review.stats")).toBeVisible()

    const beforeSendRow = screen.getByText("session.beforeSend").closest("li")!
    expect(within(beforeSendRow).getByText("Blocking")).toBeVisible()

    const turnCompletedRow = screen
      .getByText("session.turnCompleted")
      .closest("li")!
    expect(within(turnCompletedRow).getByText("Read-only")).toBeVisible()

    expect(screen.getByText("scratchpad")).toBeVisible()
    expect(screen.getByText("notes-editor")).toBeVisible()
    expect(screen.getByText("lint_workspace")).toBeVisible()
    expect(screen.getByText("format_patch")).toBeVisible()
    expect(screen.getByText("acme.review.v1")).toBeVisible()
    expect(screen.getByText("core.git.v1")).toBeVisible()
  })

  it("renders the native process execution warning with full ACP provider metadata", () => {
    renderWithIntl(
      <InstallReview
        preview={makePreview({
          capabilities: {
            riskLevel: "native",
            hasServerRuntime: false,
            hasClientUi: false,
            serverMethods: [],
            lifecycleHooks: [],
            writableFilePanels: [],
            modelTools: [],
            acpProviders: [
              {
                id: "my-agent",
                name: "My Native Agent",
                distribution: "npx",
                specSummary: "@acme/my-agent@2.4.0",
                args: ["--acp", "--sandbox=off"],
                envKeys: ["ACME_TOKEN", "ACME_ENDPOINT"],
                sha256:
                  "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
              },
            ],
            servicesProvided: [],
            servicesRequired: [],
          },
        })}
        busy={false}
        onBack={vi.fn()}
        onConfirm={vi.fn()}
      />
    )

    const alert = screen.getByRole("alert")
    expect(alert).toHaveAttribute("data-risk-warning", "native")
    expect(within(alert).getByText("Native process execution")).toBeVisible()
    expect(within(alert).getByText("My Native Agent")).toBeVisible()
    expect(within(alert).getByText("my-agent")).toBeVisible()
    expect(within(alert).getByText("npx")).toBeVisible()
    expect(within(alert).getByText("@acme/my-agent@2.4.0")).toBeVisible()
    expect(within(alert).getByText("--acp --sandbox=off")).toBeVisible()
    expect(within(alert).getByText("ACME_TOKEN, ACME_ENDPOINT")).toBeVisible()
    expect(
      within(alert).getByText(
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
      )
    ).toBeVisible()
  })

  it("derives native risk warning and provider metadata for a pure acpProviders preview even when capabilities are omitted", () => {
    renderWithIntl(
      <InstallReview
        preview={makePreview({
          manifest: {
            apiVersion: 1,
            id: "codeg.acp-provider-example",
            name: "ACP Provider Example",
            version: "0.109.0",
            contributes: {
              workspacePanels: [],
              commands: [],
              hooks: [],
              acpProviders: [
                {
                  id: "example-binary-adapter",
                  name: "Binary ACP Adapter",
                  distributionKind: "binary",
                  spec: {
                    binary: {
                      "darwin-aarch64": {
                        archive: "https://downloads.example.com/adapter.tar.gz",
                        cmd: "bin/adapter",
                        args: ["--stdio"],
                        env: { CODEG_PLUGIN_LOG: "info" },
                        sha256:
                          "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                      },
                    },
                  },
                },
              ],
            },
          },
          capabilities: undefined,
        })}
        busy={false}
        onBack={vi.fn()}
        onConfirm={vi.fn()}
      />
    )

    const alert = screen.getByRole("alert")
    expect(alert).toHaveAttribute("data-risk-warning", "native")
    expect(within(alert).getByText("Binary ACP Adapter")).toBeVisible()
    expect(within(alert).getByText("example-binary-adapter")).toBeVisible()
    expect(within(alert).getByText("binary")).toBeVisible()
    expect(within(alert).getByText("--stdio")).toBeVisible()
    expect(within(alert).getByText("CODEG_PLUGIN_LOG")).toBeVisible()
    expect(
      within(alert).getByText(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
      )
    ).toBeVisible()
  })

  it("routes local JSON manifest import through host_plugins_preview_manifest -> InstallReview -> host_plugins_confirm_install (P1-3)", async () => {
    const user = userEvent.setup()
    const previewCalls: unknown[] = []
    const confirmCalls: unknown[] = []
    const applyCalls: unknown[] = []
    const pureProviderManifestObj = {
      apiVersion: 1,
      id: "codeg.acp-provider-example",
      name: "ACP Provider Example",
      version: "0.109.0",
      contributes: {
        workspacePanels: [],
        commands: [],
        hooks: [],
        acpProviders: [
          {
            id: "example-claude-adapter",
            name: "Claude Code ACP Adapter Example",
            distributionKind: "npx" as const,
            spec: {
              npx: {
                package: "@agentclientprotocol/claude-agent-acp@0.109.0",
                cmd: "claude-agent-acp",
                args: ["--acp"],
                env: { CODEG_PLUGIN_MODE: "strict" },
              },
            },
          },
        ],
      },
    }
    const pureProviderManifest = JSON.stringify(pureProviderManifestObj)

    const transport: Transport = {
      call: vi.fn(async (command: string, args?: Record<string, unknown>) => {
        if (command === "host_plugins_list") return []
        if (command === "host_plugins_preview_manifest") {
          previewCalls.push(args)
          return {
            ticket: "ticket-manifest-123",
            manifest: pureProviderManifestObj,
            capabilities: {
              riskLevel: "native",
              hasServerRuntime: false,
              hasClientUi: false,
              serverMethods: [],
              lifecycleHooks: [],
              writableFilePanels: [],
              modelTools: [],
              acpProviders: [
                {
                  id: "example-claude-adapter",
                  name: "Claude Code ACP Adapter Example",
                  distribution: "npx",
                  specSummary:
                    "@agentclientprotocol/claude-agent-acp@0.109.0 (claude-agent-acp)",
                  args: ["--acp"],
                  envKeys: ["CODEG_PLUGIN_MODE"],
                },
              ],
              servicesProvided: [],
              servicesRequired: [],
            },
          }
        }
        if (command === "host_plugins_confirm_install") {
          confirmCalls.push(args)
          return []
        }
        if (command === "host_plugins_apply") {
          applyCalls.push(args)
          return []
        }
        return null
      }) as Transport["call"],
      subscribe: vi.fn(async () => () => {}) as Transport["subscribe"],
      isDesktop: () => false,
    }
    transportHarness.switchTransport(transport)

    const { container } = renderWithIntl(<HostPluginSettings />)
    await waitFor(() => {
      expect(screen.getByText("No plugins installed.")).toBeInTheDocument()
    })

    // QA P1: root scroll container has h-full min-h-0 overflow-y-auto for narrow viewports.
    const scrollRoot = container.querySelector(
      '[data-slot="host-plugin-settings-scroll"]'
    )
    expect(scrollRoot?.className).toContain("overflow-y-auto")
    expect(scrollRoot?.className).toContain("min-h-0")

    const input = container.querySelector(
      'input[type="file"]'
    ) as HTMLInputElement
    const file = new File([pureProviderManifest], "codeg-plugin.json", {
      type: "application/json",
    })
    Object.defineProperty(file, "text", {
      value: async () => pureProviderManifest,
    })

    await user.upload(input, file)

    // Calls host_plugins_preview_manifest and shows native InstallReview before confirming.
    const alert = await screen.findByRole("alert")
    expect(previewCalls).toEqual([{ manifest: pureProviderManifest }])
    expect(alert).toHaveAttribute("data-risk-warning", "native")
    expect(
      within(alert).getByText("Claude Code ACP Adapter Example")
    ).toBeVisible()
    expect(
      within(alert).getByText(
        "@agentclientprotocol/claude-agent-acp@0.109.0 (claude-agent-acp)"
      )
    ).toBeVisible()
    expect(within(alert).getByText("CODEG_PLUGIN_MODE")).toBeVisible()
    expect(confirmCalls).toHaveLength(0)
    expect(applyCalls).toHaveLength(0)

    await user.click(screen.getByRole("button", { name: "Install" }))
    await waitFor(() => {
      expect(confirmCalls).toEqual([{ ticket: "ticket-manifest-123" }])
    })
    expect(applyCalls).toHaveLength(0)
  })

  it("requires capability review with reviewAcknowledged: true before enabling a requiresReview plugin (P1-3)", async () => {
    const user = userEvent.setup()
    const applyCalls: unknown[] = []
    const reviewPlugin: InstalledPlugin = {
      enabled: false,
      requiresReview: true,
      reviewFingerprint: "sha256:review-fp-999",
      manifest: {
        apiVersion: 2,
        id: "acme.review-needed",
        name: "Review Needed Plugin",
        version: "2.0.0",
        server: {
          entry: "server.mjs",
          methods: [{ name: "run", inputSchema: { type: "object" } }],
        },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
      capabilities: {
        riskLevel: "elevated",
        hasServerRuntime: true,
        hasClientUi: false,
        serverMethods: ["run"],
        lifecycleHooks: [],
        writableFilePanels: [],
        modelTools: [],
        acpProviders: [],
        servicesProvided: [],
        servicesRequired: [],
      },
    }

    const transport: Transport = {
      call: vi.fn(async (command: string, args?: Record<string, unknown>) => {
        if (command === "host_plugins_list") return [reviewPlugin]
        if (command === "host_plugins_apply") {
          applyCalls.push(args)
          return [{ ...reviewPlugin, enabled: true, requiresReview: false }]
        }
        return null
      }) as Transport["call"],
      subscribe: vi.fn(async () => () => {}) as Transport["subscribe"],
      isDesktop: () => false,
    }
    transportHarness.switchTransport(transport)

    renderWithIntl(<HostPluginSettings />)
    const toggle = await screen.findByRole("switch", {
      name: "Enable Review Needed Plugin",
    })
    await user.click(toggle)

    // Must open review dialog and NOT call host_plugins_apply yet.
    expect(
      await screen.findByText("Review plugin capabilities")
    ).toBeInTheDocument()
    expect(applyCalls).toHaveLength(0)

    await user.click(screen.getByRole("button", { name: "Enable Plugin" }))
    await waitFor(() => {
      expect(applyCalls).toEqual([
        {
          mutation: {
            type: "setEnabled",
            id: "acme.review-needed",
            enabled: true,
            reviewAcknowledged: true,
            reviewFingerprint: "sha256:review-fp-999",
          },
        },
      ])
    })
  })

  it("blocks saving declarative Schema settings when a JSON textarea field contains invalid JSON (P2)", async () => {
    const user = userEvent.setup()
    const saveCalls: unknown[] = []
    const jsonFieldPlugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        apiVersion: 2,
        id: "acme.json-schema",
        name: "JSON Schema Plugin",
        version: "1.0.0",
        settings: {
          version: 1,
          defaults: {
            enabled: true,
            filters: { include: ["*.ts"] },
          },
          schema: {
            type: "object",
            properties: {
              enabled: { type: "boolean", title: "Enabled" },
              filters: { type: "object", title: "Filters" },
            },
          },
        },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
    }

    const transport: Transport = {
      call: vi.fn(async (command: string, args?: Record<string, unknown>) => {
        if (command === "host_plugins_list") return [jsonFieldPlugin]
        if (command === "host_plugins_settings") {
          const req = args?.request as {
            type: string
            value?: unknown
          }
          if (req.type === "read") {
            return {
              revision: 2,
              value: { enabled: true, filters: { include: ["*.ts"] } },
            }
          }
          if (req.type === "save") {
            saveCalls.push(args)
            return { revision: 3, value: req.value }
          }
        }
        return null
      }) as Transport["call"],
      subscribe: vi.fn(async () => () => {}) as Transport["subscribe"],
      isDesktop: () => false,
    }
    transportHarness.switchTransport(transport)

    renderWithIntl(<HostPluginSettings />)
    await user.click(
      await screen.findByRole("button", {
        name: "Settings for JSON Schema Plugin",
      })
    )

    const filtersInput = await screen.findByLabelText("Filters")
    await user.clear(filtersInput)
    fireEvent.change(filtersInput, { target: { value: "{invalid json" } })

    // Clicking Save directly (even without blurring) MUST re-parse, block save,
    // highlight invalid textarea, and surface invalidJson error.
    await user.click(screen.getByRole("button", { name: "Save" }))

    expect(saveCalls).toHaveLength(0)
    expect(filtersInput).toHaveAttribute("aria-invalid", "true")
    expect(screen.getByRole("alert")).toHaveTextContent(
      enMessages.HostPlugins.invalidJson
    )
  })

  it("omits unset optional object/array schema fields instead of serializing null when saving (P2)", async () => {
    const user = userEvent.setup()
    const saveCalls: unknown[] = []
    const optionalObjPlugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        apiVersion: 2,
        id: "acme.optional-obj",
        name: "Optional Object Plugin",
        version: "1.0.0",
        settings: {
          version: 1,
          defaults: { showEmptySuites: false },
          schema: {
            type: "object",
            properties: {
              showEmptySuites: { type: "boolean", title: "Show Empty Suites" },
              extraFilters: { type: "object", title: "Extra Filters" },
            },
            required: ["showEmptySuites"],
            additionalProperties: false,
          },
        },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
    }

    const transport: Transport = {
      call: vi.fn(async (command: string, args?: Record<string, unknown>) => {
        if (command === "host_plugins_list") return [optionalObjPlugin]
        if (command === "host_plugins_settings") {
          const req = args?.request as {
            type: string
            value?: unknown
          }
          if (req.type === "read") {
            return { revision: 1, value: { showEmptySuites: false } }
          }
          if (req.type === "save") {
            saveCalls.push(args)
            return { revision: 2, value: req.value }
          }
        }
        return null
      }) as Transport["call"],
      subscribe: vi.fn(async () => () => {}) as Transport["subscribe"],
      isDesktop: () => false,
    }
    transportHarness.switchTransport(transport)

    renderWithIntl(<HostPluginSettings />)
    await user.click(
      await screen.findByRole("button", {
        name: "Settings for Optional Object Plugin",
      })
    )

    const filtersInput = await screen.findByLabelText("Extra Filters")
    expect(filtersInput).toHaveValue("")

    const toggle = screen.getByRole("switch", { name: "Show Empty Suites" })
    await user.click(toggle)
    await user.click(screen.getByRole("button", { name: "Save" }))

    await waitFor(() => {
      expect(saveCalls).toEqual([
        {
          pluginId: "acme.optional-obj",
          request: {
            type: "save",
            revision: 1,
            value: { showEmptySuites: true },
          },
        },
      ])
    })
  })

  it("opens built-in declarative Schema settings dialog for enabled plugins without settingsPanel (QA P2)", async () => {
    const user = userEvent.setup()
    const saveCalls: unknown[] = []
    const schemaOnlyPlugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        apiVersion: 2,
        id: "codeg.tool-output-card",
        name: "Tool Output Card",
        version: "1.0.0",
        settings: {
          version: 1,
          defaults: { showEmptySuites: false },
          schema: {
            type: "object",
            properties: {
              showEmptySuites: { type: "boolean" },
            },
            required: ["showEmptySuites"],
            additionalProperties: false,
          },
        },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
    }

    const transport: Transport = {
      call: vi.fn(async (command: string, args?: Record<string, unknown>) => {
        if (command === "host_plugins_list") return [schemaOnlyPlugin]
        if (command === "host_plugins_settings") {
          const req = args?.request as {
            type: string
            revision?: number
            value?: unknown
          }
          if (req.type === "read") {
            return { revision: 3, value: { showEmptySuites: false } }
          }
          if (req.type === "save") {
            saveCalls.push(args)
            return { revision: 4, value: req.value }
          }
        }
        return null
      }) as Transport["call"],
      subscribe: vi.fn(async () => () => {}) as Transport["subscribe"],
      isDesktop: () => false,
    }
    transportHarness.switchTransport(transport)

    renderWithIntl(<HostPluginSettings />)
    const settingsBtn = await screen.findByRole("button", {
      name: "Settings for Tool Output Card",
    })
    await user.click(settingsBtn)

    const toggle = await screen.findByRole("switch", {
      name: "showEmptySuites",
    })
    expect(toggle).toHaveAttribute("aria-checked", "false")
    await user.click(toggle)
    expect(toggle).toHaveAttribute("aria-checked", "true")

    await user.click(screen.getByRole("button", { name: "Save" }))
    await waitFor(() => {
      expect(saveCalls).toEqual([
        {
          pluginId: "codeg.tool-output-card",
          request: {
            type: "save",
            revision: 3,
            value: { showEmptySuites: true },
          },
        },
      ])
    })
    expect(await screen.findByText("Settings saved.")).toBeInTheDocument()
  })

  it("renders PluginContractsSummary with provides, requires (including P1-5 providerPluginId), and publishes in InstallReview and installed list, and shows cascade disable notice", async () => {
    const user = userEvent.setup()
    const providerPlugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        apiVersion: 2,
        id: "codeg.metrics-provider",
        name: "Workspace Metrics Provider",
        version: "1.0.0",
        services: {
          provides: [
            {
              name: "workspace.metrics",
              version: 1,
              methods: ["summarize"],
              description: "Calculate workspace metrics.",
            },
          ],
        },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
    }
    const consumerPlugin: InstalledPlugin = {
      enabled: true,
      manifest: {
        apiVersion: 2,
        id: "codeg.metrics-consumer",
        name: "Workspace Metrics",
        version: "1.0.0",
        services: {
          requires: [
            {
              service: "workspace.metrics",
              minVersion: 2,
              providerPluginId: "codeg.metrics-provider",
            },
            {
              service: "optional.telemetry",
              optional: true,
            },
          ],
        },
        events: {
          publishes: [
            {
              name: "metrics.summary",
              scope: "workspace",
              description: "Metrics refreshed",
            },
          ],
        },
        contributes: {
          workspacePanels: [],
          commands: [],
          hooks: [],
        },
      },
    }

    const transport: Transport = {
      call: vi.fn(async (command: string) => {
        if (command === "host_plugins_list") {
          return [providerPlugin, consumerPlugin]
        }
        if (command === "host_plugins_apply") {
          return [
            { ...providerPlugin, enabled: false },
            { ...consumerPlugin, enabled: false },
          ]
        }
        return null
      }) as Transport["call"],
      subscribe: vi.fn(async () => () => {}) as Transport["subscribe"],
      isDesktop: () => false,
    }
    transportHarness.switchTransport(transport)

    renderWithIntl(<HostPluginSettings />)

    expect(
      await screen.findByText("Provides · workspace.metrics v1")
    ).toBeInTheDocument()
    expect(
      screen.getByText(
        "Requires · workspace.metrics >= v2 (codeg.metrics-provider)"
      )
    ).toBeInTheDocument()
    expect(
      screen.getByText("Optional · optional.telemetry")
    ).toBeInTheDocument()
    expect(
      screen.getByText("Publishes · metrics.summary (workspace)")
    ).toBeInTheDocument()

    // Disabling the provider shows a cascade notice naming the enabled dependent.
    await user.click(
      screen.getByRole("switch", {
        name: "Enable Workspace Metrics Provider",
      })
    )
    expect(
      await screen.findByText("Disabled dependent plugins: Workspace Metrics.")
    ).toBeInTheDocument()
  })
})
