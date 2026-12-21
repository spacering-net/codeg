import { render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({
  mobile: false,
  openTab: vi.fn(),
  setRoute: vi.fn(),
  openConversations: vi.fn(),
  toastError: vi.fn(),
}))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
vi.mock("@/hooks/use-mobile", () => ({ useIsMobile: () => h.mobile }))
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

import b1 from "@/i18n/extensions/B1.json"
import u3 from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  ComposerActionContribution,
  ExtensionContributions,
  MountDeclarations,
} from "@/lib/extensions/types.gen"
import type { FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { ExtensionComposerActions } from "./composer-actions"

type WithMounts = ExtensionContributions & {
  mounts?: MountDeclarations | null
}

function extension(
  instance: string,
  title: string,
  composerActions: ComposerActionContribution[]
): WithMounts {
  return {
    instance,
    activation: "a1",
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media: {},
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [
      {
        key: `ext:${instance}:board`,
        panel: {
          id: "board",
          title: { en: "Board" },
          placements: ["workspace"],
          ui: "declarative",
        },
      },
    ],
    statusBar: [],
    navBadges: [],
    mounts: { composerActions },
  }
}

const jira = extension("acme.jira", "Jira", [
  {
    id: "standup",
    title: { en: "Insert standup" },
    action: { insertText: "Yesterday:\nToday:" },
  },
  {
    id: "more",
    title: { en: "Jira tools" },
    menu: [
      { id: "sync", title: { en: "Sync" }, action: { command: "sync" } },
      { id: "board", title: { en: "Open board" }, action: { panel: "board" } },
    ],
  },
])

function show(list: WithMounts[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function Intl({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B1: b1.en, U3: u3.en } }}
    >
      {children}
    </NextIntlClientProvider>
  )
}

function buttons(): string[] {
  return [...document.querySelectorAll("[data-extension-composer-action]")].map(
    (element) => element.getAttribute("data-extension-composer-action") ?? ""
  )
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
  h.mobile = false
  h.openTab.mockReset()
  h.setRoute.mockReset()
  h.openConversations.mockReset()
  h.toastError.mockReset()
  useAppWorkspaceStore.setState({
    allFolders: [{ id: 7, path: "/repo" } as FolderDetail],
  })
})

afterEach(() => {
  resetExtensionsStore()
  useAppWorkspaceStore.setState({ allFolders: [] })
})

describe("ExtensionComposerActions", () => {
  it("renders a button per action and a one-level menu per menu action", async () => {
    show([jira])
    backend.answer("extensions_command_invoke", { kind: "ok", value: null })
    const user = userEvent.setup()
    render(
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
        />
      </Intl>
    )
    expect(buttons()).toEqual(["acme.jira/standup", "acme.jira/more"])
    const button = screen.getByRole("button", { name: "Insert standup" })
    expect(button).toHaveAttribute("title", "Insert standup")
    expect(button).not.toHaveAttribute("aria-haspopup")

    const menu = screen.getByRole("button", { name: "Jira tools" })
    expect(menu).toHaveAttribute("aria-haspopup", "menu")
    await user.click(menu)
    const items = await screen.findAllByRole("menuitem")
    expect(items.map((item) => item.textContent)).toEqual([
      "Sync",
      "Open board",
    ])
    await user.click(screen.getByRole("menuitem", { name: "Sync" }))
    await waitFor(() =>
      expect(backend.callsTo("extensions_command_invoke")).toHaveLength(1)
    )
  })

  it("inserts an action's text at the caret without sending", async () => {
    show([jira])
    const onInsertText = vi.fn<(text: string) => void>()
    const user = userEvent.setup()
    render(
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
          onInsertText={onInsertText}
        />
      </Intl>
    )
    await user.click(screen.getByRole("button", { name: "Insert standup" }))
    expect(onInsertText).toHaveBeenCalledWith("Yesterday:\nToday:")
    expect(backend.calls).toEqual([])
  })

  it("runs a command with the conversation as its args and opens a panel", async () => {
    show([
      extension("acme.ops", "Ops", [
        {
          id: "deploy",
          title: { en: "Deploy" },
          action: { command: "deploy" },
        },
        {
          id: "pinned",
          title: { en: "Deploy staging" },
          action: { command: "deploy", args: { env: "staging" } },
        },
        { id: "board", title: { en: "Board" }, action: { panel: "board" } },
      ]),
    ])
    backend.answer("extensions_command_invoke", { kind: "ok", value: null })
    const user = userEvent.setup()
    render(
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
        />
      </Intl>
    )
    await user.click(screen.getByRole("button", { name: "Deploy" }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.ops",
        command: "deploy",
        args: { conversationId: "12", folderId: "7" },
      })
    )
    await user.click(screen.getByRole("button", { name: "Deploy staging" }))
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.ops",
        command: "deploy",
        args: { env: "staging" },
      })
    )
    await user.click(screen.getByRole("button", { name: "Board" }))
    expect(h.openConversations).toHaveBeenCalledTimes(1)
    expect(h.openTab).toHaveBeenCalledWith("ext:acme.ops:board")
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("keeps at most the declared buttons per extension and stays on one row on a narrow screen", async () => {
    const many = (instance: string, count: number) =>
      extension(
        instance,
        instance,
        Array.from({ length: count }, (_, i) => ({
          id: `a${i}`,
          title: { en: `${instance} ${i}` },
          action: { insertText: `${i}` },
        }))
      )
    show([many("acme.one", 6)])
    const user = userEvent.setup()
    const { unmount } = render(
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
        />
      </Intl>
    )
    // The contract allows four per extension; the fifth and sixth are cut.
    expect(buttons()).toEqual([
      "acme.one/a0",
      "acme.one/a1",
      "acme.one/a2",
      "acme.one/a3",
    ])
    expect(
      document.querySelector("[data-extension-composer-overflow]")
    ).toBeNull()
    unmount()

    // A second extension's buttons go into the one menu.
    show([many("acme.one", 4), many("acme.two", 2)])
    const second = render(
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
        />
      </Intl>
    )
    expect(buttons()).toHaveLength(4)
    expect(
      document.querySelector("[data-extension-composer-overflow]")
    ).not.toBeNull()
    second.unmount()

    // On a phone: one menu button, nothing else, on one row.
    h.mobile = true
    render(
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
        />
      </Intl>
    )
    expect(buttons()).toEqual([])
    const overflow = screen.getByRole("button", { name: "Extension actions" })
    expect(overflow.parentElement).toHaveClass("flex-nowrap")
    await user.click(overflow)
    expect(await screen.findAllByRole("menuitem")).toHaveLength(6)
  })

  it("puts every button in the one menu while the input is on its one line", async () => {
    show([
      extension("acme.one", "acme.one", [
        { id: "a0", title: { en: "One" }, action: { insertText: "1" } },
        { id: "a1", title: { en: "Two" }, action: { insertText: "2" } },
      ]),
    ])
    const user = userEvent.setup()
    const view = (collapsed: boolean) => (
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
          collapsed={collapsed}
        />
      </Intl>
    )
    const { rerender } = render(view(true))
    expect(buttons()).toEqual([])
    await user.click(screen.getByRole("button", { name: "Extension actions" }))
    expect(await screen.findAllByRole("menuitem")).toHaveLength(2)
    await user.keyboard("{Escape}")
    // Opened: the buttons spread out again.
    rerender(view(false))
    expect(buttons()).toEqual(["acme.one/a0", "acme.one/a1"])
  })

  it("renders nothing while extensions are off", () => {
    show([jira], false)
    const { container } = render(
      <Intl>
        <ExtensionComposerActions
          conversationId={12}
          folderPath="/repo"
          disabled={false}
        />
      </Intl>
    )
    expect(container).toBeEmptyDOMElement()
    expect(backend.calls).toEqual([])
  })
})
