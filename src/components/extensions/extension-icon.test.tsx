import { render, waitFor } from "@testing-library/react"
import { Puzzle } from "lucide-react"
import { describe, expect, it } from "vitest"

import type { ExtensionContributions } from "@/lib/extensions/types.gen"

import { ExtensionIcon } from "./extension-icon"

const PNG = "data:image/png;base64,iVBORw0KGgo="

function extension(media: Record<string, string> = {}): ExtensionContributions {
  return {
    instance: "acme.jira",
    activation: "a1",
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: { en: "Jira" },
    media,
    themes: [],
    terminalThemes: [],
    quickMessages: [],
    automationTemplates: [],
    commands: [],
    panels: [],
    statusBar: [],
    navBadges: [],
  }
}

describe("ExtensionIcon", () => {
  it("shows a packaged image from the media data URL", () => {
    const { container } = render(
      <ExtensionIcon
        icon="media/icon.png"
        extension={extension({ "media/icon.png": PNG })}
        fallback={Puzzle}
        className="size-4"
      />
    )
    const image = container.querySelector("img")
    expect(image).toHaveAttribute("src", PNG)
    expect(image).toHaveAttribute("alt", "")
    expect(image).toHaveClass("size-4")
    expect(container.querySelector("svg")).toBeNull()
  })

  it("shows a lucide icon by name", async () => {
    const { container } = render(
      <ExtensionIcon
        icon="kanban"
        extension={extension()}
        fallback={Puzzle}
        className="size-4"
      />
    )
    // Loaded on demand: the icon appears once its module has.
    await waitFor(() =>
      expect(
        container.querySelector('svg[data-extension-icon="kanban"]')
      ).not.toBeNull()
    )
    expect(
      container.querySelector('svg[data-extension-icon="kanban"]')
    ).toHaveClass("size-4")
    expect(
      container.querySelector('[data-extension-icon="fallback"]')
    ).toBeNull()
  })

  it("holds the icon's place with an empty box of the same size until it loads", async () => {
    const { container } = render(
      <ExtensionIcon
        icon="layout-dashboard"
        extension={extension()}
        fallback={Puzzle}
        className="size-4"
      />
    )
    const pending = container.querySelector(
      'svg[data-extension-icon="pending"]'
    )
    expect(pending).not.toBeNull()
    expect(pending).toHaveClass("size-4")
    expect(pending).toHaveAttribute("width", "24")
    expect(pending?.childElementCount).toBe(0)
    await waitFor(() =>
      expect(
        container.querySelector('svg[data-extension-icon="layout-dashboard"]')
      ).not.toBeNull()
    )
    expect(
      container.querySelector('svg[data-extension-icon="pending"]')
    ).toBeNull()

    // Loaded once: the next one is drawn at once.
    const again = render(
      <ExtensionIcon
        icon="layout-dashboard"
        extension={extension()}
        fallback={Puzzle}
        className="size-4"
      />
    )
    expect(
      again.container.querySelector(
        'svg[data-extension-icon="layout-dashboard"]'
      )
    ).not.toBeNull()
  })

  it("falls back for a name lucide does not have, once the names have loaded", async () => {
    const { container } = render(
      <ExtensionIcon
        icon="no-such-icon-anywhere"
        extension={extension()}
        fallback={Puzzle}
        className="size-4"
      />
    )
    await waitFor(() =>
      expect(
        container.querySelector('svg[data-extension-icon="fallback"]')
      ).not.toBeNull()
    )
    expect(
      container.querySelector('svg[data-extension-icon="fallback"]')
    ).toHaveClass("lucide-puzzle", "size-4")
  })

  it("falls back when the icon cannot be resolved", () => {
    const cases: [string | null | undefined, Record<string, string>][] = [
      [null, {}],
      [undefined, {}],
      // A package file the snapshot has no image for.
      ["media/missing.png", { "media/icon.png": PNG }],
      // Only inlined images are shown, never an address to fetch.
      ["media/icon.png", { "media/icon.png": "https://example.com/x.png" }],
    ]
    for (const [icon, media] of cases) {
      const { container, unmount } = render(
        <ExtensionIcon
          icon={icon}
          extension={extension(media)}
          fallback={Puzzle}
          className="size-4"
        />
      )
      const fallback = container.querySelector(
        'svg[data-extension-icon="fallback"]'
      )
      expect(fallback).not.toBeNull()
      expect(fallback).toHaveClass("lucide-puzzle", "size-4")
      expect(container.querySelector("img")).toBeNull()
      unmount()
    }
  })
})
