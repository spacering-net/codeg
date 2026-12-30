import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({
  mobile: false,
  enabled: true,
  toastError: vi.fn(),
}))
vi.mock("@/lib/extensions/experimental", () => ({
  useExtensionsEnabled: () => h.enabled,
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
vi.mock("@/hooks/use-mobile", () => ({ useIsMobile: () => h.mobile }))
// The built-in items, as the status bar's own test stands them in.
vi.mock("@/components/layout/status-bar-stats", () => ({
  StatusBarStats: () => <span data-testid="stats" />,
}))
vi.mock("@/components/layout/status-bar-tasks", () => ({
  StatusBarTasks: () => null,
}))
vi.mock("@/components/layout/status-bar-alerts", () => ({
  StatusBarAlerts: () => <span data-testid="alerts" />,
}))
vi.mock("@/components/layout/status-bar-mcp", () => ({
  StatusBarMcp: () => <span data-testid="mcp-service" />,
}))
vi.mock("@/components/layout/status-bar-computer", () => ({
  StatusBarComputer: () => null,
}))
vi.mock("@/components/layout/status-bar-update", () => ({
  StatusBarUpdate: () => <span data-testid="update" />,
}))
vi.mock("@/components/layout/status-bar-agent-updates", () => ({
  StatusBarAgentUpdates: () => null,
}))
vi.mock("@/components/layout/command-dropdown", () => ({
  CommandDropdown: () => null,
}))
vi.mock("@/components/layout/status-bar-srn", () => ({
  StatusBarSrn: () => <span data-testid="srn" />,
}))
vi.mock("@/components/layout/status-bar-remote-access", () => ({
  StatusBarRemoteAccess: () => null,
}))

import { StatusBar } from "@/components/layout/status-bar"
import fragment from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  StatusBarItem,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { StatusBarExtensions } from "./status-bar-items"

const m = fragment.en

function item(id: string, over: Partial<StatusBarItem> = {}): StatusBarItem {
  return {
    id,
    alignment: "right",
    text: id,
    tone: "neutral",
    hidden: false,
    ...over,
  }
}

function extension(
  instance: string,
  title: string,
  statusBar: StatusBarItem[]
): ExtensionContributions {
  return {
    instance,
    activation: `${instance}-1`,
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [],
    statusBar,
    navBadges: [],
  }
}

const sentry = extension("acme.sentry", "Sentry", [
  item("errors", {
    text: "2 new errors",
    icon: "bug",
    tone: "error",
    tooltip: "<b>2</b> new errors in the last 24 hours",
    command: { id: "open-errors", args: { range: "24h" } },
  }),
  item("quiet", { text: "quiet", hidden: true }),
])
const guard = extension("acme.guard", "Guard", [
  item("blocked", { text: "3 blocked today" }),
])

function show(list: ExtensionContributions[], enabled = true) {
  h.enabled = enabled
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider locale="en" messages={{ extensions: { U3: m } }}>
      {children}
    </NextIntlClientProvider>
  )
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
  h.mobile = false
  h.enabled = true
  h.toastError.mockReset()
})

afterEach(() => {
  resetExtensionsStore()
})

describe("StatusBarExtensions", () => {
  it("shows each extension's visible items left of the built-in right items", () => {
    show([sentry, guard])
    render(
      <Intl>
        <StatusBar />
      </Intl>
    )
    const zone = document.querySelector<HTMLElement>(
      "[data-extension-status-items]"
    )
    expect(zone).not.toBeNull()
    // By instance id; the hidden item is left out.
    expect(
      [...(zone?.querySelectorAll("[data-extension-status-item]") ?? [])].map(
        (element) => element.getAttribute("data-extension-status-item")
      )
    ).toEqual(["blocked", "errors"])
    expect(screen.queryByText("quiet")).toBeNull()
    // In the right cluster, ahead of the built-in items.
    const update = screen.getByTestId("update")
    expect(zone?.parentElement).toBe(update.parentElement)
    expect(zone?.nextElementSibling).toBe(update)
    expect(zone?.parentElement?.lastElementChild).toBe(
      screen.getByTestId("alerts")
    )
  })

  it("runs the item's command on click", async () => {
    show([sentry])
    backend.answer("extensions_command_invoke", { kind: "ok", value: null })
    const user = userEvent.setup()
    render(
      <Intl>
        <StatusBarExtensions />
      </Intl>
    )
    await user.click(screen.getByRole("button", { name: /2 new errors/ }))
    await waitFor(() =>
      expect(backend.callsTo("extensions_command_invoke")).toHaveLength(1)
    )
    expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
      instance: "acme.sentry",
      command: "open-errors",
      args: { range: "24h" },
    })
    expect(h.toastError).not.toHaveBeenCalled()

    // The extension's error outcome is a toast.
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    backend.answer("extensions_command_invoke", {
      kind: "error",
      error: { code: -32004, message: "Sentry is unreachable" },
    })
    await user.click(screen.getByRole("button", { name: /2 new errors/ }))
    await waitFor(() =>
      expect(h.toastError).toHaveBeenCalledWith(
        "Sentry could not run the command",
        { description: "Sentry is unreachable" }
      )
    )
    error.mockRestore()

    // An item without a command is not a button.
    act(() => show([guard]))
    expect(screen.queryByRole("button")).toBeNull()
    expect(screen.getByText("3 blocked today")).toBeInTheDocument()
  })

  it("shows the tooltip as plain text in the title attribute", () => {
    show([sentry])
    const { container } = render(
      <Intl>
        <StatusBarExtensions />
      </Intl>
    )
    const button = screen.getByRole("button", { name: /2 new errors/ })
    expect(button).toHaveAttribute(
      "title",
      "<b>2</b> new errors in the last 24 hours\nSentry"
    )
    // Not markup: nothing of it is rendered as an element.
    expect(container.querySelector("b")).toBeNull()
    expect(button).toHaveClass("text-tone-danger")
  })

  it("follows the built-in items' mobile rules", () => {
    h.mobile = true
    show([sentry, guard])
    render(
      <Intl>
        <StatusBar />
      </Intl>
    )
    const zone = document.querySelector<HTMLElement>(
      "[data-extension-status-items]"
    )
    // In the phone bar's right cluster, ahead of its built-in items, at its
    // spacing.
    expect(zone?.nextElementSibling).toBe(screen.getByTestId("update"))
    expect(zone).toHaveClass("gap-3")
    // An item with an icon is the icon alone, as the built-in items are; its
    // text moves into the tooltip and the accessible name.
    const errors = within(zone as HTMLElement).getByRole("button", {
      name: /2 new errors/,
    })
    expect(errors).not.toHaveTextContent("2 new errors")
    // One without an icon keeps a shorter text.
    expect(
      within(zone as HTMLElement).getByText("3 blocked today")
    ).toHaveClass("max-w-16")
  })

  it("keeps compactText visible in compact mode even when an icon is set", () => {
    h.mobile = true
    const gpu = extension("acme.gpu", "GPU", [
      item("speed", {
        text: "G4 · 378 tok/s · 981 CU",
        compactText: "378t/s",
        icon: "cpu",
        tone: "success",
      }),
    ])
    show([gpu])
    render(
      <Intl>
        <StatusBar />
      </Intl>
    )
    const zone = document.querySelector<HTMLElement>(
      "[data-extension-status-items]"
    )
    expect(within(zone as HTMLElement).getByText("378t/s")).toBeInTheDocument()
  })

  it("opens an anchored popover panel on click when popover is declared", async () => {
    // Loaded first: the panel draws itself with a module it loads on opening,
    // which can take longer than `waitFor` waits.
    await import("@/components/extensions/declarative-panel/renderer")
    const user = userEvent.setup()
    const ext: ExtensionContributions = {
      ...extension("acme.gpu", "GPU", [
        item("speed", {
          text: "378 tok/s",
          icon: "cpu",
          popover: "quick",
          command: { id: "should-not-run" },
        }),
      ]),
      panels: [
        {
          key: "ext:acme.gpu:quick",
          panel: {
            id: "quick",
            title: { en: "GPU Quick" },
            placements: [],
            ui: "declarative",
          },
          spec: {
            root: "root",
            elements: {
              root: {
                type: "Text",
                props: { text: "Live GPU Popover Content" },
                children: [],
              },
            },
          },
        },
      ],
    }
    show([ext])
    render(
      <Intl>
        <StatusBarExtensions />
      </Intl>
    )
    await user.click(screen.getByRole("button", { name: /378 tok\/s/ }))
    await waitFor(() => {
      expect(screen.getByText("Live GPU Popover Content")).toBeInTheDocument()
    })
    expect(backend.calls).toEqual([])
  })

  it("runs the popover panel's actions with the window context", async () => {
    backend.answer("extensions_panel_request", { kind: "ok", value: null })
    const user = userEvent.setup()
    const ext: ExtensionContributions = {
      ...extension("acme.gpu", "GPU", [
        item("speed", { text: "378 tok/s", icon: "cpu", popover: "quick" }),
      ]),
      panels: [
        {
          key: "ext:acme.gpu:quick",
          panel: {
            id: "quick",
            title: { en: "GPU Quick" },
            placements: [],
            ui: "declarative",
          },
          spec: {
            root: "reset",
            elements: {
              reset: {
                type: "Button",
                props: { label: "Reset counters" },
                on: {
                  press: {
                    action: "codeg.request",
                    params: { name: "reset" },
                  },
                },
              },
            },
          },
        },
      ],
    }
    show([ext])
    render(
      <Intl>
        <StatusBarExtensions />
      </Intl>
    )
    await user.click(screen.getByRole("button", { name: /378 tok\/s/ }))
    await user.click(
      await screen.findByRole("button", { name: "Reset counters" })
    )

    // An open popover is on screen: the press is not held back as it would
    // be for a `workspace` panel whose aux tab is not the active one.
    await waitFor(() =>
      expect(backend.callsTo("extensions_panel_request")).toHaveLength(1)
    )
    expect(backend.lastCall("extensions_panel_request")?.args).toMatchObject({
      key: "ext:acme.gpu:quick",
      name: "reset",
      context: { folderId: null, conversationId: null },
    })
  })

  it("renders nothing while the switch is off", () => {
    show([sentry, guard], false)
    const { container } = render(
      <Intl>
        <StatusBarExtensions />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
    expect(backend.calls).toEqual([])
  })
})
