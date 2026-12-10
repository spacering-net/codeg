import { act, render, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({
  openTab: vi.fn(),
  setRoute: vi.fn(),
  openConversations: vi.fn(),
  toast: {
    info: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
  },
  deliver: vi.fn<(title: string, body: string) => Promise<void>>(),
  openUrl: vi.fn<(url: string) => Promise<void>>(),
  // Codeg's notification settings on this device.
  prefs: { enabled: true, hideBody: false },
}))
vi.mock("@/contexts/aux-panel-context", () => ({
  useOptionalAuxPanelContext: () => ({ openTab: h.openTab }),
  useOptionalAuxPanelTabs: () => ({ openTab: h.openTab }),
}))
vi.mock("@/contexts/workbench-route-context", () => ({
  useOptionalWorkbenchRoute: () => ({
    routeId: "conversations",
    isConversations: true,
    setRoute: h.setRoute,
    openConversations: h.openConversations,
  }),
}))
vi.mock("sonner", () => ({ toast: h.toast }))
vi.mock("@/lib/notification", () => ({
  deliverSystemNotification: h.deliver,
}))
vi.mock("@/lib/desktop-notification-prefs", () => ({
  getDesktopNotificationPrefs: () => h.prefs,
}))
vi.mock("@/lib/link-open", () => ({ openInSystemBrowser: h.openUrl }))
vi.mock("@/lib/api", () => ({
  personalAgentConversationTarget: vi.fn(),
  workTaskGet: vi.fn(),
}))

import fragment from "@/i18n/extensions/U3.json"
import { NOTIFY_EVENT, OPEN_PANEL_EVENT } from "@/lib/extensions/api"
import {
  createMockTransport,
  type MockTransport,
  type MockTransportMode,
} from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  ExtensionNotification,
  OpenPanelRequest,
} from "@/lib/extensions/types.gen"
import { clearTasksFocus, peekTasksFocus } from "@/lib/workbench-focus"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { ExtensionUiEvents } from "./ui-events"

const m = fragment.en
const BOARD = "ext:acme.jira:board"
const REPORT = "ext:acme.jira:report"

const jira: ExtensionContributions = {
  instance: "acme.jira",
  activation: "a1",
  revision: { kind: "installed", contentSha256: "0".repeat(64) },
  version: "1.0.0",
  title: { en: "Jira" },
  media: {},
  themes: [],
  terminalThemes: [],
  quickMessages: [],
  automationTemplates: [],
  commands: [],
  panels: [
    {
      key: BOARD,
      panel: {
        id: "board",
        title: { en: "Board" },
        placements: ["workspace", "page"],
        ui: "declarative",
      },
    },
    {
      key: REPORT,
      panel: {
        id: "report",
        title: { en: "Report" },
        placements: ["page"],
        ui: "declarative",
      },
    },
  ],
  statusBar: [],
  navBadges: [],
}

let backend: MockTransport

function show(enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map([["acme.jira", jira]]),
  })
}

async function mount(mode: MockTransportMode = "tauri") {
  backend = createMockTransport({ mode })
  const view = render(
    <NextIntlClientProvider locale="en" messages={{ extensions: { U3: m } }}>
      <ExtensionUiEvents />
    </NextIntlClientProvider>
  )
  await waitFor(() => {
    expect(backend.listenerCount(OPEN_PANEL_EVENT)).toBe(1)
    expect(backend.listenerCount(NOTIFY_EVENT)).toBe(1)
  })
  return view
}

function openPanel(request: OpenPanelRequest) {
  act(() => backend.emit(OPEN_PANEL_EVENT, request))
}

function notify(notification: ExtensionNotification) {
  act(() => backend.emit(NOTIFY_EVENT, notification))
}

beforeEach(() => {
  for (const fn of [
    h.openTab,
    h.setRoute,
    h.openConversations,
    h.toast.info,
    h.toast.success,
    h.toast.warning,
    h.toast.error,
    h.deliver,
    h.openUrl,
  ]) {
    fn.mockReset()
  }
  h.deliver.mockResolvedValue(undefined)
  h.openUrl.mockResolvedValue(undefined)
  h.prefs = { enabled: true, hideBody: false }
  useAppWorkspaceStore.setState({ activeFolderId: 7 })
  show()
})

afterEach(() => {
  clearTasksFocus(peekTasksFocus())
  resetExtensionsStore()
  useAppWorkspaceStore.setState({ activeFolderId: null })
})

describe("ExtensionUiEvents", () => {
  it("opens the panel an extension asks for in its placement", async () => {
    await mount()

    // No placement: its first one, the workspace side panel.
    openPanel({ key: BOARD })
    expect(h.openConversations).toHaveBeenCalledTimes(1)
    expect(h.openTab).toHaveBeenCalledWith(BOARD)

    // Asked for as a page.
    openPanel({ key: BOARD, placement: "page" })
    expect(h.setRoute).toHaveBeenCalledWith("extension")
    expect(useExtensionsStore.getState().pageTarget).toBe(BOARD)

    // A page-only panel opens as its page.
    h.setRoute.mockClear()
    openPanel({ key: REPORT })
    expect(h.setRoute).toHaveBeenCalledWith("extension")
    expect(useExtensionsStore.getState().pageTarget).toBe(REPORT)

    // A folder named: the window showing it opens it, the others do not.
    h.openTab.mockClear()
    openPanel({ key: BOARD, placement: "workspace", folderId: "9" })
    expect(h.openTab).not.toHaveBeenCalled()
    openPanel({ key: BOARD, placement: "workspace", folderId: "7" })
    expect(h.openTab).toHaveBeenCalledWith(BOARD)
  })

  it("shows a toast notification with its tone", async () => {
    await mount()
    notify({
      instance: "acme.jira",
      kind: "toast",
      message: "Sync finished",
      title: "Jira sync",
      tone: "success",
    })
    expect(h.toast.success).toHaveBeenCalledWith("Jira sync", {
      description: "Sync finished",
      action: undefined,
    })

    // No title: the extension's name heads it, so it is clear who speaks.
    notify({
      instance: "acme.jira",
      kind: "toast",
      message: "Token expires soon",
      tone: "warning",
      open: { kind: "url", url: "https://jira.example.com/settings" },
    })
    expect(h.toast.warning).toHaveBeenCalledTimes(1)
    const [heading, options] = h.toast.warning.mock.calls[0]
    expect(heading).toBe("Jira")
    expect(options.description).toBe("Token expires soon")
    expect(options.action.label).toBe(m.notify.open)
    options.action.onClick()
    expect(h.openUrl).toHaveBeenCalledWith("https://jira.example.com/settings")

    notify({
      instance: "acme.jira",
      kind: "toast",
      message: "Could not reach Jira",
      tone: "error",
    })
    expect(h.toast.error).toHaveBeenCalledWith("Jira", {
      description: "Could not reach Jira",
      action: undefined,
    })
    expect(h.deliver).not.toHaveBeenCalled()
  })

  it("opens the task a notification points at on the board, with its detail", async () => {
    await mount()
    notify({
      instance: "acme.jira",
      kind: "toast",
      message: "PROJ-123 is ready for review",
      tone: "info",
      open: { kind: "task", taskId: "12" },
    })
    const [, options] = h.toast.info.mock.calls[0]
    options.action.onClick()
    expect(peekTasksFocus()).toEqual({ folderId: null, taskId: 12 })
    expect(h.setRoute).toHaveBeenCalledWith("tasks")
  })

  it("shows a system notification from a server backend", async () => {
    const system: ExtensionNotification = {
      instance: "acme.jira",
      kind: "system",
      title: "Build failed",
      message: "main is red",
      tone: "info",
    }

    // A desktop client (a window on a remote server): the system's own.
    const desktop = await mount("remote")
    notify(system)
    expect(h.deliver).toHaveBeenCalledWith("Build failed", "main is red")
    expect(h.toast.info).not.toHaveBeenCalled()

    // "Hide notification contents": the extension's name, nothing it wrote.
    h.prefs = { enabled: true, hideBody: true }
    notify(system)
    expect(h.deliver).toHaveBeenLastCalledWith("Jira", "")

    // Notifications switched off: no system banner, the toast instead.
    h.prefs = { enabled: false, hideBody: false }
    notify(system)
    expect(h.deliver).toHaveBeenCalledTimes(2)
    expect(h.toast.info).toHaveBeenCalledWith("Build failed", {
      description: "main is red",
      action: undefined,
    })
    h.toast.info.mockReset()
    h.prefs = { enabled: true, hideBody: false }
    desktop.unmount()

    // A browser: a toast.
    await mount("web")
    notify(system)
    expect(h.toast.info).toHaveBeenCalledWith("Build failed", {
      description: "main is red",
      action: undefined,
    })
    expect(h.deliver).toHaveBeenCalledTimes(2)
  })

  it("drops an open-panel request for a panel that is not contributed", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {})
    await mount()
    openPanel({ key: "ext:acme.jira:gone" })
    openPanel({ key: "ext:acme.other:board" })
    // Contributed, but not offered where it is asked for.
    openPanel({ key: REPORT, placement: "workspace" })
    expect(h.openTab).not.toHaveBeenCalled()
    expect(h.setRoute).not.toHaveBeenCalled()
    expect(useExtensionsStore.getState().pageTarget).toBeNull()
    expect(warn).toHaveBeenCalled()
    warn.mockRestore()
  })

  it("does not subscribe while the switch is off", async () => {
    show(false)
    backend = createMockTransport()
    render(
      <NextIntlClientProvider locale="en" messages={{ extensions: { U3: m } }}>
        <ExtensionUiEvents />
      </NextIntlClientProvider>
    )
    expect(backend.listenerCount(OPEN_PANEL_EVENT)).toBe(0)
    expect(backend.listenerCount(NOTIFY_EVENT)).toBe(0)
    expect(backend.calls).toEqual([])

    // On: it listens; off again: it lets go.
    act(() => show(true))
    await waitFor(() => expect(backend.listenerCount(OPEN_PANEL_EVENT)).toBe(1))
    act(() => show(false))
    expect(backend.listenerCount(OPEN_PANEL_EVENT)).toBe(0)
    expect(backend.listenerCount(NOTIFY_EVENT)).toBe(0)
  })
})
