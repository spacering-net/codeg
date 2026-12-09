import { useEffect } from "react"
import { act, render, screen, waitFor, within } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const toasts = vi.hoisted(() => ({
  success: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
  warning: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: Object.assign(vi.fn(), toasts) }))
vi.mock("@/components/extensions/settings-form", () => ({
  ExtensionSettingsForm: ({ instance }: { instance: string }) => (
    <div data-testid="settings-form">{instance}</div>
  ),
}))

import { useHarnessView } from "@/contexts/harness-view-context"
import { resetExtensionsEnabled } from "@/lib/extensions/experimental"
import { useExtensionsStore } from "@/stores/extensions-store"
import {
  appCommandError,
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  ExtensionListItem,
  ExtensionStatus,
} from "@/lib/extensions/types.gen"
import type { HarnessSectionId } from "@/lib/harness-sections"
import { ExtensionsSection } from "./extensions-section"
import { detailOf, fill, listItem, m, Providers } from "./test-fixtures"

let backend: MockTransport
let sections: readonly HarnessSectionId[] = []

function Sections() {
  const view = useHarnessView()
  useEffect(() => {
    sections = view.sections
  })
  return null
}

function renderSection() {
  return render(
    <Providers>
      <Sections />
      <ExtensionsSection />
    </Providers>
  )
}

/** The list item of the row titled `title`. */
async function row(title: string): Promise<HTMLElement> {
  const name = await screen.findByText(title, { selector: "span.truncate" })
  const item = name.closest("li")
  if (!item) throw new Error(`no row for ${title}`)
  return item
}

async function openDetail(title: string) {
  const user = userEvent.setup()
  const item = await row(title)
  await user.click(within(item).getAllByRole("button")[0])
  return user
}

beforeEach(() => {
  localStorage.clear()
  resetExtensionsEnabled()
  // The switch as the window's ExtensionsSync mirrors it.
  useExtensionsStore.setState({ enabled: true })
  toasts.success.mockReset()
  toasts.error.mockReset()
  toasts.info.mockReset()
  backend = createMockTransport({ mode: "tauri" })
  backend.answer("get_experimental_settings", { extensions: true })
})

afterEach(() => {
  resetExtensionsEnabled()
  useExtensionsStore.setState(useExtensionsStore.getInitialState(), true)
})

describe("harness extensions section", () => {
  it("lists installed extensions and dev links grouped by channel", async () => {
    backend.answer("extensions_list", [
      listItem({
        instance: "codeg.jira",
        title: { en: "Jira" },
        channel: "official",
        approved: true,
        source: { kind: "srn", spec: "codeg/jira", official: true },
      }),
      listItem(),
      listItem({
        instance: "dev:acme.linear",
        title: { en: "Linear" },
        source: { kind: "dev", spec: "/src/linear", official: false },
        dev: {
          path: "/src/linear",
          generation: 1,
          consentRequired: false,
          watching: true,
          pausedInstalled: false,
        },
      }),
    ])
    renderSection()

    const official = await screen.findByRole("list", {
      name: m.section.groups.official,
    })
    const self = screen.getByRole("list", {
      name: m.section.groups.selfInstalled,
    })
    const dev = screen.getByRole("list", { name: m.section.groups.dev })
    expect(within(official).getByText("Jira")).toBeInTheDocument()
    expect(within(official).getByText(m.row.approved)).toBeInTheDocument()
    expect(within(self).getByText("Board")).toBeInTheDocument()
    expect(within(dev).getByText("Linear")).toBeInTheDocument()
    expect(within(dev).getByText(m.dev.watching)).toBeInTheDocument()
    // In this order: official, self-installed, development.
    const lists = screen
      .getAllByRole("list")
      .map((list) => list.getAttribute("aria-label"))
    expect(lists).toEqual(
      expect.arrayContaining([
        m.section.groups.official,
        m.section.groups.selfInstalled,
        m.section.groups.dev,
      ])
    )
    expect(
      lists.indexOf(m.section.groups.official) <
        lists.indexOf(m.section.groups.dev)
    ).toBe(true)
  })

  it("shows an active extension's Lucide icon in its row", async () => {
    // The list item carries only a packaged image; a Lucide name comes from
    // the contributions snapshot while the extension is active.
    backend.answer("extensions_list", [listItem()])
    const contributions: ExtensionContributions = {
      instance: "acme.board",
      activation: "a1",
      revision: { kind: "installed", contentSha256: "0".repeat(64) },
      version: "1.0.0",
      title: { en: "Board" },
      icon: "kanban",
      media: {},
      themes: [],
      terminalThemes: [],
      quickMessages: [],
      automationTemplates: [],
      commands: [],
      panels: [],
      statusBar: [],
      navBadges: [],
    }
    useExtensionsStore.setState({
      extensions: new Map([["acme.board", contributions]]),
    })
    renderSection()

    const item = await row("Board")
    await waitFor(() =>
      expect(
        item.querySelector('svg[data-extension-icon="kanban"]')
      ).not.toBeNull()
    )
  })

  it("labels a self-installed extension's source as not reviewed", async () => {
    backend.answer("extensions_list", [
      listItem(),
      listItem({
        instance: "acme.release",
        title: { en: "Release check" },
        source: {
          kind: "index",
          spec: "acme.release@0.5.0",
          index: "ACME",
          official: false,
        },
      }),
    ])
    renderSection()

    const npm = await row("Board")
    expect(npm).toHaveTextContent(`${m.source.npm} · ${m.source.notReviewed}`)
    const index = await row("Release check")
    expect(index).toHaveTextContent(
      `${fill(m.source.index, { name: "ACME" })} · ${m.source.notReviewed}`
    )
  })

  it("shows each status with its action", async () => {
    const statuses: [string, ExtensionStatus, Partial<ExtensionListItem>][] = [
      ["Cleanup", { kind: "pendingCleanup" }, {}],
      ["Switch", { kind: "switching" }, { switchingTo: "1.2.0" }],
      ["Stop", { kind: "stopping" }, {}],
      [
        "Suspend",
        { kind: "suspended", reason: { kind: "approvalWithdrawn" } },
        {},
      ],
      ["Tamper", { kind: "tampered" }, {}],
      ["Newer", { kind: "needsNewerCodeg", required: ">=0.60.0" }, {}],
      ["Platform", { kind: "unsupportedPlatform" }, {}],
      ["Paused", { kind: "pausedForDevLink" }, {}],
      ["Turned off", { kind: "disabled" }, { enabled: false }],
      ["Repair", { kind: "settingsNeedRepair" }, {}],
      ["Node", { kind: "needsNode", required: ">=20" }, {}],
      ["Crash", { kind: "errored", message: "boom" }, {}],
      [
        "Fine",
        { kind: "active" },
        {
          update: {
            kind: "available",
            version: "1.1.0",
            resolved: { kind: "dir", path: "/x" },
          },
        },
      ],
      // No code to run: on is all there is to say.
      [
        "Theme",
        { kind: "active" },
        { runsCode: false, runtime: { kind: "notRunning" }, highImpact: [] },
      ],
      // Code that starts on demand: idle, not "not running".
      ["Idle", { kind: "active" }, { runtime: { kind: "notRunning" } }],
    ]
    backend.answer(
      "extensions_list",
      statuses.map(([title, status, extra], index) =>
        listItem({
          instance: `acme.s${index}`,
          title: { en: title },
          status,
          ...extra,
        })
      )
    )
    renderSection()

    const expectations: [string, string, string | null][] = [
      ["Cleanup", m.status.pendingCleanup, null],
      ["Switch", fill(m.status.switchingTo, { version: "1.2.0" }), null],
      ["Stop", m.status.stopping, null],
      ["Suspend", m.status.suspended.approvalWithdrawn, null],
      ["Tamper", m.status.tampered, m.rowActions.reinstall],
      ["Newer", fill(m.status.needsNewerCodeg, { required: ">=0.60.0" }), null],
      ["Platform", m.status.unsupportedPlatform, null],
      ["Paused", m.status.pausedForDevLink, null],
      ["Turned off", m.status.disabled, null],
      ["Repair", m.status.settingsNeedRepair, m.rowActions.repair],
      ["Node", fill(m.status.needsNode, { required: ">=20" }), null],
      [
        "Crash",
        fill(m.status.errored, { message: "boom" }),
        m.rowActions.restart,
      ],
      ["Fine", m.runtime.running, m.rowActions.update],
      ["Theme", m.status.on, null],
      ["Idle", m.runtime.idle, null],
    ]
    for (const [title, text, action] of expectations) {
      const item = await row(title)
      expect(item).toHaveTextContent(text)
      const buttons = within(item).getAllByRole("button")
      if (action) {
        expect(buttons).toHaveLength(2)
        expect(buttons[1]).toHaveTextContent(action)
      } else {
        expect(buttons).toHaveLength(1)
      }
    }

    // "Fix settings" opens the settings dialog with the form.
    const user = userEvent.setup()
    await user.click(
      within(await row("Repair")).getByRole("button", {
        name: m.rowActions.repair,
      })
    )
    expect(await screen.findByTestId("settings-form")).toHaveTextContent(
      "acme.s9"
    )
  })

  it("keeps a row's action button inside the row's card", async () => {
    backend.answer("extensions_list", [
      listItem({ status: { kind: "errored", message: "boom" } }),
    ])
    renderSection()

    const item = await row("Board")
    const [card, action] = within(item).getAllByRole("button")
    expect(action).toHaveTextContent(m.rowActions.restart)
    // Over the card's end, not beside it; the card keeps room for it.
    expect(item).toHaveClass("relative")
    expect(action).toHaveClass("absolute")
    const room = card.querySelector('[aria-hidden="true"].invisible')
    expect(room).toHaveTextContent(m.rowActions.restart)
    expect(within(item).getAllByRole("button")).toHaveLength(2)
  })

  it("enables and disables with extensions_set_enabled", async () => {
    let enabled = true
    backend.answer("extensions_list", () => [
      listItem({
        enabled,
        status: enabled ? { kind: "active" } : { kind: "disabled" },
      }),
    ])
    backend.answer("extensions_get", () =>
      detailOf(
        listItem({
          enabled,
          status: enabled ? { kind: "active" } : { kind: "disabled" },
        })
      )
    )
    backend.answer(
      "extensions_set_enabled",
      (args: Record<string, unknown>) => {
        enabled = args.enabled === true
        return listItem({ enabled })
      }
    )
    renderSection()
    const user = await openDetail("Board")

    const toggle = await screen.findByRole("switch", {
      name: m.actions.enabled,
    })
    expect(toggle).toBeChecked()
    await user.click(toggle)
    await waitFor(() =>
      expect(backend.lastCall("extensions_set_enabled")?.args).toEqual({
        id: "acme.board",
        enabled: false,
      })
    )
    await waitFor(() =>
      expect(
        screen.getByRole("switch", { name: m.actions.enabled })
      ).not.toBeChecked()
    )
    await user.click(screen.getByRole("switch", { name: m.actions.enabled }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_set_enabled")?.args).toEqual({
        id: "acme.board",
        enabled: true,
      })
    )
  })

  it("refetches the list after each action and on installs-changed", async () => {
    backend.answer("extensions_list", [
      listItem({ status: { kind: "errored", message: "boom" } }),
    ])
    backend.answer("extensions_restart", listItem())
    renderSection()
    const item = await row("Board")
    await waitFor(() =>
      expect(backend.callsTo("extensions_list")).toHaveLength(1)
    )

    const user = userEvent.setup()
    await user.click(
      within(item).getByRole("button", { name: m.rowActions.restart })
    )
    await waitFor(() =>
      expect(backend.callsTo("extensions_list")).toHaveLength(2)
    )

    await waitFor(() =>
      expect(backend.listenerCount("extensions://installs-changed")).toBe(1)
    )
    act(() => backend.emit("extensions://installs-changed", {}))
    await waitFor(() =>
      expect(backend.callsTo("extensions_list")).toHaveLength(3)
    )
  })

  it("does not read the detail of an extension the list no longer has", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    await openDetail("Board")
    await screen.findByRole("article")
    await waitFor(() =>
      expect(backend.listenerCount("extensions://installs-changed")).toBe(1)
    )
    const reads = backend.callsTo("extensions_get").length

    // Uninstalled elsewhere: the change event comes, the list is empty.
    backend.answer("extensions_list", [])
    const lists = backend.callsTo("extensions_list").length
    act(() =>
      backend.emit("extensions://installs-changed", { instance: "acme.board" })
    )
    await waitFor(() =>
      expect(backend.callsTo("extensions_list")).toHaveLength(lists + 1)
    )
    await act(async () => {
      for (let i = 0; i < 10; i += 1) await Promise.resolve()
    })
    expect(backend.callsTo("extensions_get")).toHaveLength(reads)
  })

  it("shows the detail with integrity, grants and contributions", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    await openDetail("Board")

    const detail = await screen.findByRole("article")
    await within(detail).findByText(m.detail.integrity.intact)
    expect(detail).toHaveTextContent(
      fill(m.detail.integrity.treeHash, { hash: "9f2c…e41a" })
    )
    expect(backend.lastCall("extensions_get")?.args).toEqual({
      instance: "acme.board",
    })
    // Grants, worded, with their raw names.
    expect(
      within(detail).getByText(m.capabilities.conversationsRead)
    ).toBeInTheDocument()
    expect(within(detail).getByText("conversations:read")).toBeInTheDocument()
    expect(within(detail).getByText(m.hooks.prompt)).toBeInTheDocument()
    // Contributions from the manifest.
    const contributions = within(detail).getByRole("list", {
      name: m.detail.contrib.title,
    })
    expect(contributions).toHaveTextContent(
      fill(m.detail.contrib.panel, { title: "Kanban" })
    )
    expect(contributions).toHaveTextContent(
      fill(m.detail.contrib.command, { title: "Sync" })
    )
    expect(contributions).toHaveTextContent("search-issues")
    // The data directory's size.
    expect(detail).toHaveTextContent("12 KB")
    // It has settings to open.
    expect(
      within(detail).getByRole("button", { name: m.actions.settings })
    ).toBeInTheDocument()
  })

  it("offers no settings for an extension without any and says a theme styles one mode", async () => {
    const theme = listItem({
      title: { en: "Dusk" },
      runsCode: false,
      runtime: { kind: "notRunning" },
      highImpact: [],
    })
    const base = detailOf(theme)
    backend.answer("extensions_list", [theme])
    backend.answer(
      "extensions_get",
      detailOf(theme, {
        manifest: {
          ...base.manifest,
          capabilities: [],
          contributes: {
            themes: [
              {
                id: "dusk",
                title: { en: "Dusk" },
                dark: { primary: "oklch(0.7 0.1 250)" },
              },
            ],
          },
        },
      })
    )
    renderSection()
    await openDetail("Dusk")

    const detail = await screen.findByRole("article")
    const contributions = await within(detail).findByRole("list", {
      name: m.detail.contrib.title,
    })
    expect(contributions).toHaveTextContent(
      fill(m.detail.contrib.theme, { title: "Dusk" })
    )
    expect(contributions).toHaveTextContent(m.detail.contrib.darkOnly)
    expect(
      within(detail).queryByRole("button", { name: m.actions.settings })
    ).not.toBeInTheDocument()
  })

  it("keeps Settings when the detail could not be read", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.fail(
      "extensions_get",
      appCommandError("io_error", "disk unreadable")
    )
    renderSection()
    await openDetail("Board")

    const detail = await screen.findByRole("article")
    expect(
      await within(detail).findByRole("button", { name: m.actions.settings })
    ).toBeInTheDocument()
  })

  it("shows the package's README in the detail, folded when long", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.answer(
      "extensions_get",
      detailOf(listItem(), {
        readme:
          "# Board\n\nA **kanban** board. See [the docs](https://acme.dev/docs).\n",
      })
    )
    renderSection()
    await openDetail("Board")

    const detail = await screen.findByRole("article")
    const about = (
      await within(detail).findByRole("heading", { name: m.detail.about })
    ).closest("section")!
    expect(
      await within(about).findByText("kanban", { selector: "strong" })
    ).toBeInTheDocument()
    expect(within(about).getByText("the docs")).toBeInTheDocument()
    // Short: shown whole, nothing to unfold.
    expect(
      within(about).queryByRole("button", { name: m.detail.readmeMore })
    ).toBeNull()
  })

  it("folds a long README until asked, and shows no About without one", async () => {
    const long = Array.from({ length: 40 }, (_, i) => `Line ${i + 1}.\n`).join(
      "\n"
    )
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem(), { readme: long }))
    const first = renderSection()
    await openDetail("Board")

    const more = await screen.findByRole("button", {
      name: m.detail.readmeMore,
    })
    expect(more).toHaveAttribute("aria-expanded", "false")
    expect(document.querySelector("[data-folded]")).not.toBeNull()
    const user = userEvent.setup()
    await user.click(more)
    expect(
      screen.getByRole("button", { name: m.detail.readmeLess })
    ).toHaveAttribute("aria-expanded", "true")
    expect(document.querySelector("[data-folded]")).toBeNull()
    first.unmount()

    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    await openDetail("Board")
    const detail = await screen.findByRole("article")
    await within(detail).findByText(m.detail.integrity.intact)
    expect(
      within(detail).queryByRole("heading", { name: m.detail.about })
    ).toBeNull()
  })

  it("says where an extension came from in plain rows", async () => {
    const official = listItem({
      instance: "codeg.jira",
      title: { en: "Jira" },
      channel: "official",
      source: {
        kind: "srn",
        spec: "srn:spacering-net/jira",
        resolved: "rev 1",
        official: true,
      },
      approved: true,
    })
    backend.answer("extensions_list", [official])
    backend.answer(
      "extensions_get",
      detailOf(official, {
        srn: { itemRef: "spacering-net/jira", revision: 1, approved: true },
      })
    )
    const first = renderSection()
    await openDetail("Jira")

    let source = (
      await screen.findByRole("heading", { name: m.detail.source })
    ).closest("section")!
    expect(source).toHaveTextContent(m.detail.from + m.channel.official)
    expect(source).toHaveTextContent(m.detail.review + m.source.approved)
    expect(source).toHaveTextContent(
      m.detail.location +
        fill(m.detail.srnItem, { ref: "spacering-net/jira", revision: "1" })
    )
    first.unmount()

    // Self-installed from npm: not reviewed, and the spec it came from.
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    await openDetail("Board")
    source = (
      await screen.findByRole("heading", { name: m.detail.source })
    ).closest("section")!
    expect(source).toHaveTextContent(m.detail.from + m.channel.npm)
    expect(source).toHaveTextContent(m.detail.review + m.source.notReviewed)
    expect(source).toHaveTextContent("npm:@acme/board → @acme/board@1.0.0")
  })

  it("marks high-impact abilities in the detail, not in the list", async () => {
    const item = listItem({
      highImpact: [
        "runsCode",
        "answersPermissions",
        "rewritesPrompts",
        "addsAgentTools",
      ],
    })
    backend.answer("extensions_list", [item])
    backend.answer("extensions_get", detailOf(item))
    renderSection()

    // The list stays a list: what an extension may do is the detail's.
    const line = await row("Board")
    for (const label of [
      m.highImpact.runsCode,
      m.highImpact.answersPermissions,
      m.highImpact.rewritesPrompts,
      m.highImpact.addsAgentTools,
    ]) {
      expect(line).not.toHaveTextContent(label)
    }

    await openDetail("Board")
    const marks = await screen.findByRole("list", { name: m.highImpact.label })
    expect(within(marks).getAllByRole("listitem")).toHaveLength(4)
  })

  const available = {
    kind: "available",
    version: "1.1.0",
    resolved: {
      kind: "npm",
      registry: "https://registry.npmjs.org",
      package: "@acme/board",
      version: "1.1.0",
      tarball: "https://registry.npmjs.org/x.tgz",
      integrity: "sha512-x",
    },
  } as const

  it("checks for updates now and shows the result", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    const checkedAtMs = Date.now()
    backend.answer("extensions_check_updates", [
      { id: "acme.board", check: available, checkedAtMs },
    ])
    renderSection()
    const user = await openDetail("Board")

    // The backend keeps the result: the list read after the check has it.
    backend.answer("extensions_list", [
      listItem({ update: available, updateCheckedAtMs: checkedAtMs }),
    ])
    await user.click(
      await screen.findByRole("button", { name: m.detail.updates.checkNow })
    )
    expect(
      await screen.findByText(
        fill(m.detail.updates.availableVersion, { version: "1.1.0" })
      )
    ).toBeInTheDocument()
    expect(backend.lastCall("extensions_check_updates")?.args).toEqual({
      id: "acme.board",
    })
  })

  it("follows the list row, not an earlier check, once the install changed", async () => {
    // E2E-A F1: "Check now" found 1.1.0; the update installed it, and the
    // backend dropped that check. The detail must not offer 1.1.0 again.
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    backend.answer("extensions_check_updates", [
      { id: "acme.board", check: available, checkedAtMs: Date.now() },
    ])
    renderSection()
    const user = await openDetail("Board")

    backend.answer("extensions_list", [listItem({ version: "1.1.0" })])
    await user.click(
      await screen.findByRole("button", { name: m.detail.updates.checkNow })
    )
    // Settled (no longer "checking"): what the row says, which is nothing.
    expect(await screen.findByText(m.detail.updates.never)).toBeInTheDocument()
    await waitFor(() =>
      expect(backend.callsTo("extensions_list").length).toBeGreaterThan(1)
    )
    expect(
      screen.queryByText(
        fill(m.detail.updates.availableVersion, { version: "1.1.0" })
      )
    ).not.toBeInTheDocument()
  })

  it("restarts an errored extension", async () => {
    const errored = listItem({ status: { kind: "errored", message: "boom" } })
    backend.answer("extensions_list", [errored])
    backend.answer("extensions_get", detailOf(errored))
    backend.answer("extensions_restart", listItem())
    renderSection()

    const item = await row("Board")
    expect(item).toHaveTextContent(fill(m.status.errored, { message: "boom" }))
    const user = userEvent.setup()
    await user.click(
      within(item).getByRole("button", { name: m.rowActions.restart })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_restart")?.args).toEqual({
        instance: "acme.board",
      })
    )

    // The detail says it too, with the logs beside the restart.
    await user.click(within(item).getAllByRole("button")[0])
    const banner = await screen.findByRole("status", {
      name: (_, element) =>
        element.textContent?.includes(
          fill(m.status.errored, { message: "boom" })
        ) ?? false,
    })
    expect(
      within(banner).getByRole("button", { name: m.rowActions.restart })
    ).toBeInTheDocument()
    expect(
      within(banner).getByRole("button", { name: m.actions.logs })
    ).toBeInTheDocument()
  })

  it("renders no section while the switch is off", async () => {
    useExtensionsStore.setState({ enabled: false })
    backend.answer("extensions_list", [listItem()])
    const { container } = renderSection()

    await act(async () => {
      await Promise.resolve()
    })
    expect(container).toBeEmptyDOMElement()
    expect(backend.callsTo("extensions_list")).toHaveLength(0)
    expect(sections).not.toContain("extensions")
  })
})
