import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const flags = vi.hoisted(() => ({ enabled: true }))

vi.mock("@/lib/extensions/experimental", () => ({
  useExtensionsEnabled: () => flags.enabled,
}))
// The frame panel asks the backend for its document on mount.
vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)
// The declarative panel's body is a lazy chunk of its own; which panel the
// host picked shows on the panel's root.
vi.mock("@/components/extensions/declarative-panel/renderer", () => ({
  default: () => null,
}))

import fragment from "@/i18n/extensions/F0.json"
import frFragment from "@/i18n/extensions/FR.json"
import u5Fragment from "@/i18n/extensions/U5.json"
import { createMockTransport } from "@/lib/extensions/mock-transport"
import type {
  ExtensionContributions,
  PanelView,
} from "@/lib/extensions/types.gen"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import { ExtensionPanelHost, findPanel } from "./panel-host"

function panel(id: string, ui: string): PanelView {
  return {
    key: `ext:acme.jira:${id}`,
    panel: {
      id,
      title: { en: id },
      placements: ["workspace", "page"],
      ui: ui as PanelView["panel"]["ui"],
    },
  }
}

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
    panel("issue", "declarative"),
    panel("board", "frame"),
    panel("map", "canvas3d"),
  ],
  statusBar: [],
  navBadges: [],
}

function renderHost(panelKey: string) {
  return render(
    <NextIntlClientProvider
      locale="en"
      messages={{
        extensions: { F0: fragment.en, FR: frFragment.en, U5: u5Fragment.en },
      }}
    >
      <ExtensionPanelHost panelKey={panelKey} placement="workspace" />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  flags.enabled = true
  createMockTransport()
    .answer("extensions_frame_open", {
      frameId: "f-1",
      instance: "acme.jira",
      panel: "board",
      activation: "a1",
      html: "<!doctype html><html><body>board</body></html>",
      credential: "c0ffee",
      methods: [],
    })
    .answer("extensions_frame_close", null)
  useExtensionsStore.setState({
    extensions: new Map([["acme.jira", jira]]),
  })
})

afterEach(() => {
  resetExtensionsStore()
})

describe("ExtensionPanelHost", () => {
  it("renders no panel while the switch is off", () => {
    flags.enabled = false
    const { container } = renderHost("ext:acme.jira:issue")
    expect(container).toBeEmptyDOMElement()
  })

  it("hands a declarative panel to the json-render panel", () => {
    const { container } = renderHost("ext:acme.jira:issue")
    const root = container.querySelector('[data-ext-panel="declarative"]')
    expect(root).toHaveAttribute("data-panel-key", "ext:acme.jira:issue")
  })

  it("hands a frame panel to the iframe panel", () => {
    const { container } = renderHost("ext:acme.jira:board")
    expect(
      container.querySelector('[data-panel-key="ext:acme.jira:board"]')
    ).not.toBeNull()
    expect(container.querySelector('[data-ext-panel="declarative"]')).toBeNull()
  })

  it("says a newer Codeg is needed for a ui it does not know", () => {
    renderHost("ext:acme.jira:map")
    expect(screen.getByRole("status")).toHaveTextContent(
      fragment.en.panel.needsNewerCodeg
    )
  })

  it("says the panel is unavailable when it is not contributed now", () => {
    renderHost("ext:acme.jira:gone")
    expect(screen.getByRole("status")).toHaveTextContent(
      fragment.en.panel.unavailable
    )
    renderHost("ext:acme.other:issue")
    expect(screen.getAllByRole("status")).toHaveLength(2)
  })

  it("finds a panel by key and nothing for a malformed key", () => {
    const extensions = new Map([["acme.jira", jira]])
    expect(findPanel(extensions, "ext:acme.jira:board")?.view.panel.id).toBe(
      "board"
    )
    expect(findPanel(extensions, "board")).toBeNull()
  })
})
