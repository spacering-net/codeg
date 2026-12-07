import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

const flags = vi.hoisted(() => ({ enabled: true }))

vi.mock("@/lib/extensions/experimental", () => ({
  useExtensionsEnabled: () => flags.enabled,
}))

import fragment from "@/i18n/extensions/F0.json"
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
      messages={{ extensions: { F0: fragment.en } }}
    >
      <ExtensionPanelHost panelKey={panelKey} placement="workspace" />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  flags.enabled = true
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
    const stub = container.querySelector('[data-ext-stub="U5"]')
    expect(stub).toHaveAttribute("data-panel-key", "ext:acme.jira:issue")
  })

  it("hands a frame panel to the iframe panel", () => {
    const { container } = renderHost("ext:acme.jira:board")
    expect(container.querySelector('[data-ext-stub="FR"]')).not.toBeNull()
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
