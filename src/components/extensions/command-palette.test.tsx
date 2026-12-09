import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({ toastError: vi.fn() }))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))
vi.mock("@/hooks/use-is-mac", () => ({ useIsMac: () => true }))

import fragment from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  CommandContribution,
  ExtensionContributions,
} from "@/lib/extensions/types.gen"
import { getDynamicShortcuts } from "@/lib/keyboard-shortcuts"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { CommandPalette, CommandPaletteHost } from "./command-palette"

const m = fragment.en

function extension(
  instance: string,
  title: string,
  commands: CommandContribution[]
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
    commands,
    panels: [],
    statusBar: [],
    navBadges: [],
  }
}

const jira = extension("acme.jira", "Jira", [
  { id: "refresh", title: { en: "Refresh board" }, keybinding: "Mod+Shift+J" },
  // ⌘K is the built-in search: it stays the search.
  { id: "comment", title: { en: "Comment on issue" }, keybinding: "Mod+K" },
])
const sentry = extension("acme.sentry", "Sentry", [
  { id: "errors", title: { en: "Open error list" } },
])

function show(list: ExtensionContributions[], enabled = true) {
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

function pressPalette() {
  act(() => {
    fireEvent.keyDown(document, { key: "P", metaKey: true, shiftKey: true })
  })
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
  h.toastError.mockReset()
  localStorage.clear()
})

afterEach(() => {
  resetExtensionsStore()
})

describe("CommandPalette / CommandPaletteHost", () => {
  it("opens with Mod+Shift+P and not while the switch is off", async () => {
    show([jira], false)
    const { rerender } = render(
      <Intl>
        <CommandPaletteHost />
      </Intl>
    )
    pressPalette()
    expect(screen.queryByRole("dialog")).toBeNull()

    act(() => show([jira]))
    rerender(
      <Intl>
        <CommandPaletteHost />
      </Intl>
    )
    pressPalette()
    expect(await screen.findByRole("dialog")).toBeInTheDocument()
    expect(screen.getByPlaceholderText(m.palette.placeholder)).toHaveFocus()

    // The same chord closes it.
    pressPalette()
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull())
  })

  it("lists extension commands with their extension name as a keyword", async () => {
    show([jira, sentry])
    const user = userEvent.setup()
    render(
      <Intl>
        <CommandPalette open onOpenChange={() => {}} />
      </Intl>
    )
    expect(screen.getByText(m.palette.extensionCommands)).toBeInTheDocument()
    expect(screen.getAllByRole("option").map((row) => row.textContent)).toEqual(
      [
        expect.stringContaining("Refresh board"),
        expect.stringContaining("Comment on issue"),
        expect.stringContaining("Open error list"),
      ]
    )

    // Typing the extension's name finds its commands, and only those.
    await user.type(
      screen.getByPlaceholderText(m.palette.placeholder),
      "sentry"
    )
    await waitFor(() => expect(screen.getAllByRole("option")).toHaveLength(1))
    expect(screen.getByRole("option")).toHaveTextContent("Open error list")
    expect(screen.getByRole("option")).toHaveTextContent("Sentry")
  })

  it("shows a command's keybinding at the row's end", () => {
    show([jira, sentry])
    render(
      <Intl>
        <CommandPalette open onOpenChange={() => {}} />
      </Intl>
    )
    const [refresh, comment, errors] = screen.getAllByRole("option")
    const shortcut = refresh.querySelector('[data-slot="command-shortcut"]')
    expect(shortcut).toHaveTextContent("⌘⇧J")
    expect(refresh.lastElementChild).toBe(shortcut)
    // A keybinding taken by a built-in shortcut is not active, and says so.
    expect(comment).toHaveTextContent(m.palette.keybindingClash)
    expect(comment.querySelector('[data-slot="command-shortcut"]')).toHaveClass(
      "line-through"
    )
    expect(errors.querySelector('[data-slot="command-shortcut"]')).toBeNull()
  })

  it("runs the selected command with invokeCommand and closes", async () => {
    show([jira, sentry])
    backend.answer("extensions_command_invoke", { kind: "ok", value: 1 })
    const onOpenChange = vi.fn()
    const user = userEvent.setup()
    render(
      <Intl>
        <CommandPalette open onOpenChange={onOpenChange} />
      </Intl>
    )
    await user.click(screen.getByRole("option", { name: /Open error list/ }))
    expect(onOpenChange).toHaveBeenCalledWith(false)
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.sentry",
        command: "errors",
        args: null,
      })
    )
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("reports a command's error outcome as a toast", async () => {
    show([sentry])
    backend.answer("extensions_command_invoke", {
      kind: "error",
      error: { code: -32603, message: "Token expired" },
    })
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    const user = userEvent.setup()
    render(
      <Intl>
        <CommandPalette open onOpenChange={() => {}} />
      </Intl>
    )
    await user.click(screen.getByRole("option", { name: /Open error list/ }))
    await waitFor(() =>
      expect(h.toastError).toHaveBeenCalledWith(
        "Sentry could not run the command",
        { description: "Token expired" }
      )
    )
    error.mockRestore()
  })

  it("renders extension command titles as text only", () => {
    show([
      extension("acme.evil", "Evil", [
        {
          id: "x",
          title: { en: '<img src="x" onerror="alert(1)">Run' },
        },
      ]),
    ])
    render(
      <Intl>
        <CommandPalette open onOpenChange={() => {}} />
      </Intl>
    )
    const row = screen.getByRole("option")
    expect(row).toHaveTextContent('<img src="x" onerror="alert(1)">Run')
    expect(document.querySelector("[role=dialog] img")).toBeNull()
  })

  it("runs a command by its keybinding and leaves a built-in chord alone", async () => {
    show([jira])
    backend.answer("extensions_command_invoke", { kind: "ok", value: null })
    render(
      <Intl>
        <CommandPaletteHost />
      </Intl>
    )
    await waitFor(() =>
      expect(getDynamicShortcuts().map((entry) => entry.key)).toEqual([
        "ext:acme.jira:refresh",
      ])
    )
    act(() => {
      fireEvent.keyDown(document, { key: "j", metaKey: true, shiftKey: true })
    })
    await waitFor(() =>
      expect(backend.lastCall("extensions_command_invoke")?.args).toEqual({
        instance: "acme.jira",
        command: "refresh",
        args: null,
      })
    )
    // ⌘K is the search's, not the extension's.
    act(() => {
      fireEvent.keyDown(document, { key: "k", metaKey: true })
    })
    expect(backend.callsTo("extensions_command_invoke")).toHaveLength(1)
  })
})
