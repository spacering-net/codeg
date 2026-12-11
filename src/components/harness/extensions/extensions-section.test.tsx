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
const formMounts = vi.hoisted(() => ({ count: 0 }))
vi.mock("@/components/extensions/settings-form", async () => {
  const { useState } = await import("react")
  return {
    ExtensionSettingsForm: ({ instance }: { instance: string }) => {
      // Each mount reads the settings afresh.
      const [mount] = useState(() => (formMounts.count += 1))
      return (
        <div data-testid="settings-form" data-mount={mount}>
          {instance}
        </div>
      )
    },
  }
})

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
  SrnStatus,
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
    // No review mark in the row: the group says it is official.
    expect(within(official).queryByRole("img")).toBeNull()
    // The group says where it came from; the row says which one it is.
    expect(within(official).getByText("codeg.jira")).toBeInTheDocument()
    expect(within(official).queryByText(m.source.official)).toBeNull()
    expect(within(self).getByText("Board")).toBeInTheDocument()
    expect(within(dev).getByText("Linear")).toBeInTheDocument()
    expect(within(dev).getByText("acme.linear")).toBeInTheDocument()
    expect(within(dev).queryByText(m.row.devLink)).toBeNull()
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

  it("starts a self-installed row's second line with its ID, not its channel", async () => {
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
    expect(npm).toHaveTextContent("acme.board")
    expect(npm).not.toHaveTextContent(m.channel.npm)
    const index = await row("Release check")
    expect(index).toHaveTextContent("acme.release")
    expect(index).not.toHaveTextContent("ACME")
  })

  it("ends each row with its status as one badge, and nothing else to press", async () => {
    const statuses: [string, ExtensionStatus, Partial<ExtensionListItem>][] = [
      ["Cleanup", { kind: "pendingCleanup" }, {}],
      ["Switch", { kind: "switching" }, { switchingTo: "1.2.0" }],
      ["Stop", { kind: "stopping" }, {}],
      ["Newer", { kind: "needsNewerCodeg", required: ">=0.60.0" }, {}],
      ["Platform", { kind: "unsupportedPlatform" }, {}],
      ["Linked away", { kind: "pausedForDevLink" }, {}],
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
      ["On demand", { kind: "active" }, { runtime: { kind: "notRunning" } }],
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

    // The badge's word, and the full wording it carries as its title.
    const expectations: [string, string, string][] = [
      ["Cleanup", m.badge.cleaning, m.status.pendingCleanup],
      [
        "Switch",
        m.badge.updating,
        fill(m.status.switchingTo, { version: "1.2.0" }),
      ],
      ["Stop", m.badge.stopping, m.status.stopping],
      [
        "Newer",
        m.badge.needsNewerCodeg,
        fill(m.status.needsNewerCodeg, { required: ">=0.60.0" }),
      ],
      ["Platform", m.badge.unsupported, m.status.unsupportedPlatform],
      ["Linked away", m.badge.paused, m.status.pausedForDevLink],
      ["Turned off", m.badge.disabled, m.status.disabled],
      ["Repair", m.badge.needsSettings, m.status.settingsNeedRepair],
      [
        "Node",
        m.badge.needsNode,
        fill(m.status.needsNode, { required: ">=20" }),
      ],
      ["Crash", m.badge.errored, fill(m.status.errored, { message: "boom" })],
      ["Fine", m.badge.running, m.runtime.running],
      ["Theme", m.badge.on, m.status.on],
      ["On demand", m.badge.idle, m.runtime.idle],
    ]
    for (const [title, badge, full] of expectations) {
      const item = await row(title)
      const word = within(item).getByText(badge)
      expect(word).toHaveAttribute("title", full)
      // The row is one button: its actions are the detail's.
      expect(within(item).getAllByRole("button")).toHaveLength(1)
    }
    // An update shows beside the version.
    expect(
      within(await row("Fine")).getByRole("img", {
        name: fill(m.row.updateTo, { version: "1.1.0" }),
      })
    ).toBeInTheDocument()
  })

  it("opens an extension waiting for settings on its Settings tab", async () => {
    const waiting = listItem({ status: { kind: "settingsNeedRepair" } })
    backend.answer("extensions_list", [waiting])
    backend.answer("extensions_get", detailOf(waiting))
    renderSection()
    const user = await openDetail("Board")

    const settings = await screen.findByRole("tab", {
      name: new RegExp(m.tabs.settings),
    })
    expect(settings).toHaveAttribute("aria-selected", "true")
    expect(await screen.findByTestId("settings-form")).toHaveTextContent(
      "acme.board"
    )
    // The strip says what is missing; its button is not needed while the
    // form is open.
    const strip = screen
      .getByText(m.strip.needsSettings)
      .closest('[role="status"]')!
    expect(
      within(strip as HTMLElement).queryByRole("button", {
        name: m.strip.fill,
      })
    ).toBeNull()

    // Elsewhere, the strip's button brings the form back.
    await user.click(screen.getByRole("tab", { name: m.tabs.about }))
    await user.click(await screen.findByRole("button", { name: m.strip.fill }))
    expect(
      screen.getByRole("tab", { name: new RegExp(m.tabs.settings) })
    ).toHaveAttribute("aria-selected", "true")

    // Once the settings let it start, the page stays where it is.
    backend.answer("extensions_list", [listItem()])
    act(() => backend.emit("extensions://installs-changed", {}))
    const item = await row("Board")
    await waitFor(() =>
      expect(within(item).getByText(m.badge.running)).toBeInTheDocument()
    )
    expect(
      screen.getByRole("tab", { name: new RegExp(m.tabs.settings) })
    ).toHaveAttribute("aria-selected", "true")
  })

  it("opens a row waiting for settings on Settings each time it is opened", async () => {
    const waiting = listItem({ status: { kind: "settingsNeedRepair" } })
    const other = listItem({ instance: "acme.other", title: { en: "Other" } })
    backend.answer("extensions_list", [waiting, other])
    backend.answer("extensions_get", (args: Record<string, unknown>) =>
      detailOf(args.instance === "acme.other" ? other : waiting)
    )
    renderSection()
    const user = await openDetail("Board")
    const settingsTab = () =>
      screen.getByRole("tab", { name: new RegExp(m.tabs.settings) })

    await waitFor(() =>
      expect(settingsTab()).toHaveAttribute("aria-selected", "true")
    )
    await user.click(screen.getByRole("tab", { name: m.tabs.about }))
    expect(settingsTab()).toHaveAttribute("aria-selected", "false")

    // The row it is on keeps the tab looked at.
    await user.click(within(await row("Board")).getByRole("button"))
    expect(settingsTab()).toHaveAttribute("aria-selected", "false")

    // Away and back: its first tab, not the one looked at last.
    await user.click(within(await row("Other")).getByRole("button"))
    await screen.findByRole("heading", { level: 2, name: "Other" })
    await user.click(within(await row("Board")).getByRole("button"))
    await waitFor(() =>
      expect(settingsTab()).toHaveAttribute("aria-selected", "true")
    )
  })

  it("reads the settings again once the extension is turned on", async () => {
    let enabled = false
    const item = () =>
      listItem({
        enabled,
        status: enabled ? { kind: "active" } : { kind: "disabled" },
      })
    backend.answer("extensions_list", () => [item()])
    backend.answer("extensions_get", () => detailOf(item()))
    backend.answer(
      "extensions_set_enabled",
      (args: Record<string, unknown>) => {
        enabled = args.enabled === true
        return item()
      }
    )
    renderSection()
    const user = await openDetail("Board")

    await user.click(
      await screen.findByRole("tab", { name: new RegExp(m.tabs.settings) })
    )
    const before = (await screen.findByTestId("settings-form")).dataset.mount
    await user.click(
      await screen.findByRole("button", { name: m.actions.enable })
    )
    // Turning it on wrote the record the form was read at.
    await waitFor(() =>
      expect(screen.getByTestId("settings-form").dataset.mount).not.toBe(before)
    )
  })

  it("keeps a development link's settings form when only its version moves", async () => {
    let version = "1.0.0"
    let generation = 1
    const linked = () =>
      listItem({
        instance: "dev:acme.linear",
        title: { en: "Linear" },
        version,
        source: { kind: "dev", spec: "/src/linear", official: false },
        dev: {
          path: "/src/linear",
          generation,
          consentRequired: false,
          watching: true,
          pausedInstalled: false,
        },
        autoAnswerPermissions: false,
      })
    backend.answer("extensions_list", () => [linked()])
    backend.answer("extensions_get", () => detailOf(linked()))
    renderSection()
    const user = await openDetail("Linear")

    await user.click(
      await screen.findByRole("tab", { name: new RegExp(m.tabs.settings) })
    )
    const before = (await screen.findByTestId("settings-form")).dataset.mount
    version = "1.0.1"
    const lists = backend.callsTo("extensions_list").length
    act(() => backend.emit("extensions://installs-changed", {}))
    await waitFor(() =>
      expect(backend.callsTo("extensions_list").length).toBeGreaterThan(lists)
    )
    await waitFor(() =>
      expect(
        within(screen.getByRole("article")).getAllByText(/v1\.0\.1/).length
      ).toBeGreaterThan(0)
    )
    expect(screen.getByTestId("settings-form").dataset.mount).toBe(before)

    // Linked again: a new link, read afresh.
    generation = 2
    act(() => backend.emit("extensions://installs-changed", {}))
    await waitFor(() =>
      expect(screen.getByTestId("settings-form").dataset.mount).not.toBe(before)
    )
  })

  it("offers no logs for an errored extension that runs no code", async () => {
    const theme = listItem({
      runsCode: false,
      runtime: { kind: "notRunning" },
      highImpact: [],
      status: { kind: "errored", message: "catalog check failed" },
    })
    backend.answer("extensions_list", [theme])
    backend.answer("extensions_get", detailOf(theme))
    renderSection()
    await openDetail("Board")

    expect(await screen.findByText("catalog check failed")).toBeInTheDocument()
    expect(screen.queryByRole("tab", { name: m.tabs.logs })).toBeNull()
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

    // The switch sits at the end of the status strip, which offers no logs
    // (the Logs tab does).
    const disable = await screen.findByRole("button", {
      name: m.actions.disable,
    })
    const strip = disable.closest('[role="status"]') as HTMLElement
    expect(strip).not.toBeNull()
    expect(
      within(strip).getByRole("button", { name: m.actions.more })
    ).toBeInTheDocument()
    expect(
      within(strip).queryByRole("button", { name: m.tabs.logs })
    ).toBeNull()
    await user.click(disable)
    await waitFor(() =>
      expect(backend.lastCall("extensions_set_enabled")?.args).toEqual({
        id: "acme.board",
        enabled: false,
      })
    )
    // Off: the strip says what went, and the button turns it back on.
    expect(await screen.findByText(m.strip.disabledHint)).toBeInTheDocument()
    await user.click(
      await screen.findByRole("button", { name: m.actions.enable })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_set_enabled")?.args).toEqual({
        id: "acme.board",
        enabled: true,
      })
    )
  })

  it("keeps the rest of what to do with an extension in the menu beside it", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    const user = await openDetail("Board")

    await user.click(
      await screen.findByRole("button", { name: m.actions.more })
    )
    const items = (await screen.findAllByRole("menuitem")).map(
      (item) => item.textContent
    )
    expect(items).toEqual([
      m.actions.reinstall,
      m.actions.replaceSource,
      m.actions.uninstall,
    ])
  })

  it("refetches the list after each action and on installs-changed", async () => {
    const errored = listItem({ status: { kind: "errored", message: "boom" } })
    backend.answer("extensions_list", [errored])
    backend.answer("extensions_get", detailOf(errored))
    backend.answer("extensions_restart", listItem())
    renderSection()
    const user = await openDetail("Board")
    await waitFor(() =>
      expect(backend.callsTo("extensions_list")).toHaveLength(1)
    )

    await user.click(
      await screen.findByRole("button", { name: m.actions.restart })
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

  it("reads the list once for a burst of installs-changed", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    await waitFor(() =>
      expect(backend.listenerCount("extensions://installs-changed")).toBe(1)
    )
    await waitFor(() =>
      expect(backend.callsTo("extensions_list").length).toBeGreaterThan(0)
    )
    const lists = backend.callsTo("extensions_list").length

    // An extension restarting after crashes: one event each time.
    act(() => {
      for (let i = 0; i < 5; i += 1) {
        backend.emit("extensions://installs-changed", {
          instance: "acme.board",
        })
      }
    })
    await waitFor(() =>
      expect(backend.callsTo("extensions_list")).toHaveLength(lists + 1)
    )
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 300))
    })
    expect(backend.callsTo("extensions_list")).toHaveLength(lists + 1)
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

  it("shows the detail with its source, grants and contributions", async () => {
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    const user = await openDetail("Board")

    const detail = await screen.findByRole("article")
    const source = (
      await within(detail).findByRole("heading", { name: m.detail.source })
    ).closest("section")!
    // The data directory's size; nothing checks the installed files.
    await waitFor(() => expect(source).toHaveTextContent("12 KB"))
    expect(source).not.toHaveTextContent("9f2c…e41a")
    expect(backend.lastCall("extensions_get")?.args).toEqual({
      instance: "acme.board",
    })
    // It has settings: their tab says how many.
    expect(
      within(detail).getByRole("tab", { name: new RegExp(m.tabs.settings) })
    ).toHaveTextContent("2")

    await user.click(within(detail).getByRole("tab", { name: m.tabs.grants }))
    // Grants, worded, with their raw names.
    expect(
      await within(detail).findByText(m.capabilities.conversationsRead)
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
    const user = await openDetail("Dusk")

    const detail = await screen.findByRole("article")
    // No process: no Logs; nothing to set: no Settings.
    await within(detail).findByText(m.strip.noCode)
    expect(
      within(detail)
        .getAllByRole("tab")
        .map((tab) => tab.textContent)
    ).toEqual([m.tabs.about, m.tabs.grants])
    await user.click(within(detail).getByRole("tab", { name: m.tabs.grants }))
    const contributions = await within(detail).findByRole("list", {
      name: m.detail.contrib.title,
    })
    expect(contributions).toHaveTextContent(
      fill(m.detail.contrib.theme, { title: "Dusk" })
    )
    expect(contributions).toHaveTextContent(m.detail.contrib.darkOnly)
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
      await within(detail).findByRole("tab", {
        name: new RegExp(m.tabs.settings),
      })
    ).toBeInTheDocument()
  })

  it("shows the package's README whole on the About tab", async () => {
    const long = Array.from({ length: 40 }, (_, i) => `Line ${i + 1}.\n`).join(
      "\n"
    )
    backend.answer("extensions_list", [listItem()])
    backend.answer(
      "extensions_get",
      detailOf(listItem(), {
        readme: `# Board\n\nA **kanban** board. See [the docs](https://acme.dev/docs).\n\n${long}`,
      })
    )
    const first = renderSection()
    await openDetail("Board")

    const about = await screen.findByRole("tabpanel")
    expect(
      await within(about).findByText("kanban", { selector: "strong" })
    ).toBeInTheDocument()
    expect(within(about).getByText("the docs")).toBeInTheDocument()
    // Long or short, all of it: nothing folds.
    expect(within(about).getByText("Line 40.")).toBeInTheDocument()
    expect(document.querySelector("[data-folded]")).toBeNull()
    first.unmount()

    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    await openDetail("Board")
    expect(await screen.findByText(m.detail.noReadme)).toBeInTheDocument()
  })

  it("says where an extension came from on one line each", async () => {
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
      srnStatus: { kind: "revisionWithdrawn" },
    })
    backend.answer("extensions_list", [official])
    backend.answer(
      "extensions_get",
      detailOf(official, {
        srn: { itemRef: "spacering-net/jira", revision: 4, approved: true },
      })
    )
    const first = renderSection()
    await openDetail("Jira")

    let source = (
      await screen.findByRole("heading", { name: m.detail.source })
    ).closest("section")!
    expect(source).toHaveTextContent(m.detail.channel + "spacering-net/jira")
    expect(source).toHaveTextContent(m.detail.review + m.source.approved)
    // What the official center last said of it: shown, nothing more.
    expect(source).toHaveTextContent(
      m.srnStatus.label + m.srnStatus.revisionWithdrawn
    )
    // Which release it is, on the version card.
    const version = screen
      .getByRole("heading", { name: m.version.title })
      .closest("section")!
    expect(version).toHaveTextContent(
      fill(m.version.revision, { revision: "4" })
    )
    expect(screen.getByText(m.detail.reviewed)).toBeInTheDocument()
    first.unmount()

    // Self-installed from npm: not reviewed, and the spec it came from.
    backend.answer("extensions_list", [listItem()])
    backend.answer("extensions_get", detailOf(listItem()))
    renderSection()
    await openDetail("Board")
    source = (
      await screen.findByRole("heading", { name: m.detail.source })
    ).closest("section")!
    expect(source).toHaveTextContent(m.detail.channel + "npm:@acme/board")
    expect(source).toHaveTextContent(m.detail.review + m.source.notReviewed)
    expect(source).not.toHaveTextContent(m.srnStatus.label)
  })

  it("says the official center has not been asked yet in the detail", async () => {
    const official = listItem({
      channel: "official",
      source: { kind: "srn", spec: "srn:acme/board", official: true },
      approved: true,
      srnStatus: { kind: "notChecked" },
    })
    backend.answer("extensions_list", [official])
    backend.answer("extensions_get", detailOf(official))
    renderSection()
    await openDetail("Board")

    const source = (
      await screen.findByRole("heading", { name: m.detail.source })
    ).closest("section")!
    expect(source).toHaveTextContent(m.srnStatus.label + m.srnStatus.notChecked)
  })

  it("marks a row only when the official center's word is not normal", async () => {
    const official = (title: string, srnStatus: SrnStatus) =>
      listItem({
        instance: `codeg.${title.toLowerCase()}`,
        title: { en: title },
        channel: "official",
        source: { kind: "srn", spec: `srn:acme/${title}`, official: true },
        approved: true,
        srnStatus,
      })
    backend.answer("extensions_list", [
      official("Fine", { kind: "ok" }),
      official("Unchecked", { kind: "notChecked" }),
      official("Yanked", { kind: "revisionWithdrawn" }),
      official("Advised", { kind: "advisory", id: "adv-7" }),
      listItem(),
    ])
    renderSection()

    const yanked = await row("Yanked")
    expect(
      within(yanked).getByRole("img", { name: m.srnStatus.revisionWithdrawn })
    ).toBeInTheDocument()
    // Only a mark: it still runs.
    expect(yanked).toHaveTextContent(m.badge.running)
    const advised = await row("Advised")
    expect(
      within(advised).getByRole("img", {
        name: fill(m.srnStatus.advisory, { id: "adv-7" }),
      })
    ).toBeInTheDocument()
    for (const title of ["Fine", "Unchecked", "Board"]) {
      expect(within(await row(title)).queryByRole("img")).toBeNull()
    }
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

    const user = await openDetail("Board")
    await user.click(await screen.findByRole("tab", { name: m.tabs.grants }))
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

  it("checks for updates on the version card and offers the newer one there", async () => {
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
      await screen.findByRole("button", { name: m.actions.checkUpdates })
    )
    const version = (
      await screen.findByRole("heading", { name: m.version.title })
    ).closest("section")!
    expect(
      await within(version).findByRole("button", {
        name: fill(m.version.updateTo, { version: "1.1.0" }),
      })
    ).toBeInTheDocument()
    expect(version).toHaveTextContent(m.version.available)
    expect(version).toHaveTextContent(m.version.current + "v1.0.0")
    expect(version).toHaveTextContent(m.version.next + "v1.1.0")
    expect(backend.lastCall("extensions_check_updates")?.args).toEqual({
      id: "acme.board",
    })
    // Nothing about updates in the header.
    const header = screen.getByRole("heading", { level: 2 }).closest("header")!
    expect(header).not.toHaveTextContent("1.1.0")
  })

  it("shows the update at work while the newer revision is staged", async () => {
    const item = listItem({ update: available })
    backend.answer("extensions_list", [item])
    backend.answer("extensions_get", detailOf(item))
    const staging = backend.defer("extensions_preview_update")
    renderSection()
    const user = await openDetail("Board")

    const update = await screen.findByRole("button", {
      name: fill(m.version.updateTo, { version: "1.1.0" }),
    })
    await user.click(update)
    // Busy until the dialog can show: no second click meanwhile.
    await waitFor(() => expect(update).toBeDisabled())
    expect(update.querySelector(".animate-spin")).not.toBeNull()
    staging.reject(new Error("offline"))
    await waitFor(() => expect(update).toBeEnabled())
    expect(update.querySelector(".animate-spin")).toBeNull()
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
      await screen.findByRole("button", { name: m.actions.checkUpdates })
    )
    // Settled (no longer "checking"): what the row says, which is nothing.
    expect(await screen.findByText(m.detail.updates.never)).toBeInTheDocument()
    await waitFor(() =>
      expect(backend.callsTo("extensions_list").length).toBeGreaterThan(1)
    )
    expect(
      screen.queryByRole("button", {
        name: fill(m.version.updateTo, { version: "1.1.0" }),
      })
    ).not.toBeInTheDocument()
  })

  it("restarts an errored extension from the status strip, with its logs a tab away", async () => {
    const errored = listItem({ status: { kind: "errored", message: "boom" } })
    backend.answer("extensions_list", [errored])
    backend.answer("extensions_get", detailOf(errored))
    backend.answer("extensions_restart", listItem())
    backend.answerOnce("extensions_logs", {
      lines: [],
      next: 0,
      gap: false,
      runtime: { kind: "notRunning" },
    })
    backend.defer("extensions_logs")
    renderSection()

    const item = await row("Board")
    expect(within(item).getByText(m.badge.errored)).toBeInTheDocument()
    const user = await openDetail("Board")

    const strip = (await screen.findByText("boom")).closest(
      '[role="status"]'
    ) as HTMLElement
    expect(strip).toHaveTextContent(m.badge.errored)
    await user.click(
      within(strip).getByRole("button", { name: m.actions.restart })
    )
    await waitFor(() =>
      expect(backend.lastCall("extensions_restart")?.args).toEqual({
        instance: "acme.board",
      })
    )

    await user.click(screen.getByRole("tab", { name: m.tabs.logs }))
    expect(screen.getByRole("tab", { name: m.tabs.logs })).toHaveAttribute(
      "aria-selected",
      "true"
    )
    expect(
      await screen.findByRole("log", { name: m.logs.label })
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
