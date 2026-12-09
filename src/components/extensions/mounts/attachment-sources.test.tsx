import { act, fireEvent, render, screen, waitFor } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import type { ReactNode } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
const h = vi.hoisted(() => ({ toastError: vi.fn() }))
vi.mock("sonner", () => ({ toast: { error: h.toastError } }))

import {
  DropdownMenu,
  DropdownMenuContent,
} from "@/components/ui/dropdown-menu"
import b1 from "@/i18n/extensions/B1.json"
import u3 from "@/i18n/extensions/U3.json"
import {
  createMockTransport,
  type MockTransport,
} from "@/lib/extensions/mock-transport"
import type {
  AttachmentResolveResult,
  AttachmentSourceContribution,
  ExtensionContributions,
  MountDeclarations,
} from "@/lib/extensions/types.gen"
import type { FolderDetail } from "@/lib/types"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  ATTACHMENT_SEARCH_DEBOUNCE_MS,
  ExtensionAttachmentSourceItems,
} from "./attachment-sources"

type WithMounts = ExtensionContributions & {
  mounts?: MountDeclarations | null
}

const PNG = "data:image/png;base64,iVBORw0KGgo="

function extension(
  instance: string,
  title: string,
  attachmentSources: AttachmentSourceContribution[],
  media: Record<string, string> = {}
): WithMounts {
  return {
    instance,
    activation: "a1",
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: title },
    media,
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [],
    statusBar: [],
    navBadges: [],
    mounts: { attachmentSources },
  }
}

const jira = extension(
  "acme.jira",
  "Jira",
  [
    {
      id: "issues",
      title: { en: "Jira issues" },
      icon: "media/jira.png",
      placeholder: { en: "Search issues" },
    },
  ],
  { "media/jira.png": PNG }
)
const wiki = extension("acme.wiki", "Wiki", [
  { id: "pages", title: { en: "Wiki pages" } },
])

function show(list: WithMounts[], enabled = true) {
  useExtensionsStore.setState({
    enabled,
    phase: "ready",
    extensions: new Map(list.map((entry) => [entry.instance, entry])),
  })
}

function Menu({ children }: { children: ReactNode }) {
  return (
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { B1: b1.en, U3: u3.en } }}
    >
      <DropdownMenu open>
        <DropdownMenuContent>{children}</DropdownMenuContent>
      </DropdownMenu>
    </NextIntlClientProvider>
  )
}

function trigger(key: string): HTMLElement {
  const element = document.querySelector<HTMLElement>(
    `[data-extension-attachment-source="${key}"]`
  )
  if (!element) throw new Error(`no source ${key}`)
  return element
}

/** Lets the mock transport's promise chain settle. */
async function settle() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve()
  })
}

let backend: MockTransport

beforeEach(() => {
  backend = createMockTransport()
  h.toastError.mockReset()
  useAppWorkspaceStore.setState({
    allFolders: [{ id: 7, path: "/repo" } as FolderDetail],
  })
})

afterEach(() => {
  vi.useRealTimers()
  resetExtensionsStore()
  useAppWorkspaceStore.setState({ allFolders: [] })
})

describe("ExtensionAttachmentSourceItems", () => {
  it("adds one menu entry per declared source with its title and icon", () => {
    show([jira, wiki])
    render(
      <Menu>
        <ExtensionAttachmentSourceItems
          conversationId={12}
          folderPath="/repo"
        />
      </Menu>
    )
    const entries = document.querySelectorAll(
      "[data-extension-attachment-source]"
    )
    expect(entries).toHaveLength(2)
    expect(trigger("acme.jira/issues")).toHaveTextContent("Jira issues")
    expect(trigger("acme.jira/issues").querySelector("img")).toHaveAttribute(
      "src",
      PNG
    )
    expect(trigger("acme.wiki/pages")).toHaveTextContent("Wiki pages")
    expect(
      trigger("acme.wiki/pages").querySelector(
        '[data-extension-icon="fallback"]'
      )
    ).not.toBeNull()
    // Nothing is asked until a source is opened.
    expect(backend.calls).toEqual([])
  })

  it("debounces the search and drops answers for an older query", async () => {
    vi.useFakeTimers()
    show([jira])
    const first = backend.defer("extensions_contrib_request")
    const second = backend.defer("extensions_contrib_request")
    render(
      <Menu>
        <ExtensionAttachmentSourceItems
          conversationId={12}
          folderPath="/repo"
        />
      </Menu>
    )
    fireEvent.click(trigger("acme.jira/issues"))
    // Opening asks for suggestions at once.
    act(() => {
      vi.advanceTimersByTime(0)
    })
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(1)
    expect(backend.lastCall("extensions_contrib_request")?.args).toEqual({
      instance: "acme.jira",
      kind: "attachmentSearch",
      id: "issues",
      input: { query: "", conversationId: "12", folderId: "7" },
    })

    const box = screen.getByRole("searchbox", { name: "Search issues" })
    fireEvent.change(box, { target: { value: "a" } })
    act(() => {
      vi.advanceTimersByTime(100)
    })
    fireEvent.change(box, { target: { value: "ac" } })
    act(() => {
      vi.advanceTimersByTime(ATTACHMENT_SEARCH_DEBOUNCE_MS - 1)
    })
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(1)
    act(() => {
      vi.advanceTimersByTime(1)
    })
    expect(backend.callsTo("extensions_contrib_request")).toHaveLength(2)
    expect(
      (
        backend.lastCall("extensions_contrib_request")?.args.input as {
          query: string
        }
      ).query
    ).toBe("ac")

    second.resolve({
      kind: "ok",
      value: { items: [{ id: "ACME-2", title: "ACME-2 Crash" }] },
    })
    await settle()
    // The answer to the older (empty) query comes last and is dropped.
    first.resolve({
      kind: "ok",
      value: { items: [{ id: "OLD-1", title: "OLD-1 Stale" }] },
    })
    await settle()
    expect(screen.getByRole("menuitem", { name: /ACME-2 Crash/ })).toBeTruthy()
    expect(screen.queryByText("OLD-1 Stale")).toBeNull()
  })

  it("attaches the resolved text snapshot under its name", async () => {
    show([jira])
    const onAttach = vi.fn<(attachment: AttachmentResolveResult) => void>()
    backend.answerOnce("extensions_contrib_request", {
      kind: "ok",
      value: {
        items: [
          {
            id: "ACME-42",
            title: "ACME-42 Login fails",
            description: "Open · High",
          },
        ],
      },
    })
    const snapshot: AttachmentResolveResult = {
      name: "ACME-42.md",
      text: "# Login fails\n\nSteps…",
      mimeType: "text/markdown",
    }
    backend.answerOnce("extensions_contrib_request", {
      kind: "ok",
      value: snapshot,
    })
    render(
      <Menu>
        <ExtensionAttachmentSourceItems
          conversationId={12}
          folderPath="/repo"
          onAttach={onAttach}
        />
      </Menu>
    )
    fireEvent.click(trigger("acme.jira/issues"))
    const item = await screen.findByRole("menuitem", {
      name: /ACME-42 Login fails/,
    })
    fireEvent.click(item)
    await waitFor(() => expect(onAttach).toHaveBeenCalledWith(snapshot))
    expect(backend.lastCall("extensions_contrib_request")?.args).toEqual({
      instance: "acme.jira",
      kind: "attachmentResolve",
      id: "issues",
      input: { itemId: "ACME-42", conversationId: "12", folderId: "7" },
    })
    expect(h.toastError).not.toHaveBeenCalled()
  })

  it("shows the extension's error and attaches nothing when resolving fails", async () => {
    show([jira])
    const onAttach = vi.fn()
    backend.answerOnce("extensions_contrib_request", {
      kind: "ok",
      value: { items: [{ id: "ACME-42", title: "ACME-42 Login fails" }] },
    })
    backend.answerOnce("extensions_contrib_request", {
      kind: "error",
      error: { code: -32004, message: "Jira is unreachable" },
    })
    const error = vi.spyOn(console, "error").mockImplementation(() => {})
    render(
      <Menu>
        <ExtensionAttachmentSourceItems
          conversationId={null}
          folderPath={null}
          onAttach={onAttach}
        />
      </Menu>
    )
    fireEvent.click(trigger("acme.jira/issues"))
    fireEvent.click(
      await screen.findByRole("menuitem", { name: /ACME-42 Login fails/ })
    )
    await waitFor(() =>
      expect(h.toastError).toHaveBeenCalledWith(
        "Jira could not attach the item",
        { description: "Jira is unreachable" }
      )
    )
    expect(onAttach).not.toHaveBeenCalled()
    error.mockRestore()
  })

  it("renders nothing while extensions are off", () => {
    show([jira, wiki], false)
    render(
      <Menu>
        <ExtensionAttachmentSourceItems
          conversationId={12}
          folderPath="/repo"
        />
      </Menu>
    )
    expect(
      document.querySelector("[data-extension-attachment-source]")
    ).toBeNull()
    expect(backend.calls).toEqual([])
  })
})
