import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
} from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { createElement } from "react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"

vi.mock("@/lib/transport", async () =>
  (await import("@/lib/extensions/mock-transport")).mockTransportModule()
)

import { AppearanceProvider } from "@/components/appearance-provider"
import {
  AUTOMATION_TEMPLATES,
  extensionAutomationTemplates,
  templateToDraft,
  type AutomationTemplate,
} from "@/components/automations/automation-templates"
import { TemplateGallery } from "@/components/automations/template-gallery"
import { useAppearance } from "@/hooks/use-appearance"
import fragment from "@/i18n/extensions/U6.json"
import enMessages from "@/i18n/messages/en.json"
import {
  APPEARANCE_INIT_SCRIPT,
  STORAGE_KEY_CUSTOM_THEME,
  STORAGE_KEY_EXTENSION_THEME,
  STORAGE_KEY_EXTENSION_THEME_CACHE,
  STORAGE_KEY_TERMINAL_COLORS,
} from "@/lib/appearance-script"
import { getTerminalTheme } from "@/lib/terminal/theme"
import { THEME_COLORS } from "@/lib/theme-presets"
import type { QuickMessage } from "@/lib/types"
import {
  resetExtensionsStore,
  useExtensionsStore,
} from "@/stores/extensions-store"

import {
  extensionCacheScope,
  extensionTerminalColors,
  isExtensionQuickMessage,
  isExtensionThemeValue,
  lookupExtensionTheme,
  mergeTokenOverrides,
  notifyExtensionThemeApplied,
  offeredQuickMessages,
  offeredTerminalThemes,
  offeredThemes,
  readExtensionThemeCache,
  readTerminalColorsChoice,
  setTerminalColorsChoice,
  shownExtensionTheme,
  subscribeTerminalColors,
  useOfferedQuickMessages,
} from "./declarative-contributions"
import { primeExtensionsEnabled, resetExtensionsEnabled } from "./experimental"
import { createMockTransport } from "./mock-transport"
import type {
  AutomationTemplateContribution,
  ExtensionContributions,
  QuickMessageContribution,
  TerminalThemeContribution,
  ThemeContribution,
} from "./types.gen"

/** The schema's theme sample (`acme.dusk`): its four declarative lists. */
const sample = JSON.parse(
  readFileSync(
    resolve(
      process.cwd(),
      "src-tauri/crates/codeg-extension/schema/samples/manifest-theme.json"
    ),
    "utf8"
  )
) as {
  id: string
  title: Record<string, string>
  contributes: {
    themes: ThemeContribution[]
    terminalThemes: TerminalThemeContribution[]
    quickMessages: QuickMessageContribution[]
    automationTemplates: AutomationTemplateContribution[]
  }
}

const THEME_KEY = "ext:acme.dusk:dusk"
const PNG = "data:image/png;base64,iVBORw0KGgo="

function dusk(
  overrides: Partial<ExtensionContributions> = {}
): ExtensionContributions {
  return {
    instance: sample.id,
    activation: "a1",
    revision: { kind: "installed", contentSha256: "0".repeat(64) },
    version: "1.0.0",
    title: sample.title,
    media: {},
    themes: sample.contributes.themes,
    terminalThemes: sample.contributes.terminalThemes,
    quickMessages: sample.contributes.quickMessages,
    automationTemplates: sample.contributes.automationTemplates,
    commands: [],
    panels: [],
    statusBar: [],
    navBadges: [],
    ...overrides,
  }
}

/** The store as the sync leaves it after a snapshot, switch on. */
function showExtensions(...extensions: ExtensionContributions[]) {
  primeExtensionsEnabled(true)
  useExtensionsStore.setState({
    enabled: true,
    phase: "ready",
    generation: "g1",
    extensions: new Map(extensions.map((ext) => [ext.instance, ext])),
  })
}

function runInitScript() {
  ;(0, eval)(APPEARANCE_INIT_SCRIPT)
}

function cssVar(token: string): string {
  return document.documentElement.style.getPropertyValue(`--${token}`)
}

/** Shows the choice and picks the sample theme. */
function Probe() {
  const { extensionTheme, setExtensionTheme } = useAppearance()
  return createElement(
    "button",
    { type: "button", onClick: () => setExtensionTheme(THEME_KEY) },
    `choice:${extensionTheme ?? "none"}`
  )
}

function renderAppearance() {
  return render(createElement(AppearanceProvider, null, createElement(Probe)))
}

const MESSAGES = {
  ...enMessages,
  extensions: {
    ...(enMessages as { extensions?: Record<string, unknown> }).extensions,
    U6: fragment.en,
  },
}

beforeEach(() => {
  createMockTransport({ mode: "web" })
  localStorage.clear()
  document.documentElement.removeAttribute("style")
  document.documentElement.removeAttribute("data-theme")
  document.documentElement.removeAttribute("data-workspace-bg")
  document.documentElement.classList.remove("dark")
  window.history.replaceState({}, "", "/")
  resetExtensionsEnabled()
  resetExtensionsStore()
})

afterEach(() => {
  cleanup()
  resetExtensionsStore()
  resetExtensionsEnabled()
  document.documentElement.removeAttribute("style")
  document.documentElement.classList.remove("dark")
})

describe("declarative contributions", () => {
  it("offers extension themes next to the built-in ones", () => {
    showExtensions(dusk())

    const themes = offeredThemes(useExtensionsStore.getState(), "en")

    expect(themes).toEqual([
      {
        key: THEME_KEY,
        title: "Dusk",
        extensionTitle: "Dusk",
        swatch: {
          light: "hsl(250deg 60% 50%)",
          dark: "oklch(0.7 0.15 260 / 90%)",
        },
        styles: { light: true, dark: true },
      },
    ])
    // A group of its own: the built-in presets stay the closed set.
    expect(THEME_COLORS).toHaveLength(12)
    expect(THEME_COLORS as readonly string[]).not.toContain(THEME_KEY)
    // The theme's title follows the language, `en` when it has no other.
    expect(offeredThemes(useExtensionsStore.getState(), "ja")[0].title).toBe(
      "Dusk"
    )
  })

  it("says which modes a theme styles, so the picker can say it of one that styles only one", () => {
    const [theme] = sample.contributes.themes!
    showExtensions(
      dusk({ themes: [{ id: theme.id, title: theme.title, dark: theme.dark }] })
    )
    const [darkOnly] = offeredThemes(useExtensionsStore.getState(), "en")
    expect(darkOnly.styles).toEqual({ light: false, dark: true })

    // A palette without a `primary` still styles its mode: no swatch, but
    // not "dark only".
    showExtensions(
      dusk({
        themes: [
          {
            id: theme.id,
            title: theme.title,
            light: { background: "oklch(0.98 0 0)" },
            dark: theme.dark,
          },
        ],
      })
    )
    const [both] = offeredThemes(useExtensionsStore.getState(), "en")
    expect(both.swatch.light).toBeNull()
    expect(both.styles).toEqual({ light: true, dark: true })
  })

  it("names the shown extension theme as the current one, while it is offered", () => {
    showExtensions(dusk())
    const themes = offeredThemes(useExtensionsStore.getState(), "en")

    expect(shownExtensionTheme(themes, THEME_KEY)?.title).toBe("Dusk")
    // None chosen, or its extension away: the preset is the current one.
    expect(shownExtensionTheme(themes, null)).toBeNull()
    expect(shownExtensionTheme([], THEME_KEY)).toBeNull()
  })

  it("applies an extension theme's tokens without a first-frame flash", () => {
    showExtensions(dusk())
    renderAppearance()

    fireEvent.click(screen.getByRole("button"))

    // Applied at once, and only on this machine.
    expect(localStorage.getItem(STORAGE_KEY_EXTENSION_THEME)).toBe(THEME_KEY)
    expect(cssVar("background")).toBe("#fafafa")
    expect(cssVar("radius")).toBe("0.625rem")
    expect(readExtensionThemeCache("local")).toEqual({
      key: THEME_KEY,
      light: {
        primary: "hsl(250deg 60% 50%)",
        background: "#fafafa",
        radius: "0.625rem",
      },
      dark: {
        primary: "oklch(0.7 0.15 260 / 90%)",
        background: "#1b1d2b",
        radius: "10px",
      },
    })

    // Next launch: the inline script paints it before React or any snapshot.
    cleanup()
    document.documentElement.removeAttribute("style")
    resetExtensionsStore()
    localStorage.setItem("theme", "light")
    runInitScript()
    expect(cssVar("background")).toBe("#fafafa")
    expect(cssVar("radius")).toBe("0.625rem")

    // Hydrating before the snapshot keeps it (no flash back to the preset).
    renderAppearance()
    expect(screen.getByRole("button")).toHaveTextContent(`choice:${THEME_KEY}`)
    expect(cssVar("background")).toBe("#fafafa")
  })

  it("falls back to the default theme while the chosen extension theme is away and keeps the choice", () => {
    showExtensions(dusk())
    renderAppearance()
    fireEvent.click(screen.getByRole("button"))
    expect(cssVar("background")).toBe("#fafafa")

    // Uninstalled (or disabled): the snapshot no longer has it.
    act(() => {
      useExtensionsStore.setState({ extensions: new Map() })
    })
    expect(cssVar("background")).toBe("")
    expect(cssVar("radius")).toBe("")
    expect(localStorage.getItem(STORAGE_KEY_EXTENSION_THEME)).toBe(THEME_KEY)
    expect(screen.getByRole("button")).toHaveTextContent(`choice:${THEME_KEY}`)
    // Nothing left for the next first frame to paint.
    expect(readExtensionThemeCache("local")).toBeNull()

    // Back again: the kept choice applies once more.
    act(() => {
      useExtensionsStore.setState({
        extensions: new Map([[sample.id, dusk()]]),
      })
    })
    expect(cssVar("background")).toBe("#fafafa")
    expect(readExtensionThemeCache("local")?.key).toBe(THEME_KEY)
  })

  it("offers extension terminal colors with follow-the-theme as default", () => {
    showExtensions(dusk())

    expect(offeredTerminalThemes(useExtensionsStore.getState(), "en")).toEqual([
      { key: THEME_KEY, title: "Dusk", extensionTitle: "Dusk" },
    ])
    // Default: follow the interface theme, i.e. today's colors.
    expect(readTerminalColorsChoice()).toBeNull()
    document.documentElement.classList.add("dark")
    expect(getTerminalTheme(null).background).toBe("#1a1a1a")

    const heard = vi.fn()
    const stop = subscribeTerminalColors(heard)
    setTerminalColorsChoice(THEME_KEY)
    expect(heard).toHaveBeenCalledTimes(1)
    expect(localStorage.getItem(STORAGE_KEY_TERMINAL_COLORS)).toBe(THEME_KEY)

    const theme = getTerminalTheme(null)
    expect(theme.background).toBe("#1b1d2b")
    expect(theme.cursorAccent).toBe("#1b1d2b")
    expect(theme.foreground).toBe("#e5e7eb")
    expect(theme.brightBlue).toBe("#93c5fd")
    // Colors the scheme leaves out keep the built-in ones.
    expect(theme.red).toBe("#f87171")

    // Its extension away: the default again, the choice kept.
    act(() => {
      useExtensionsStore.setState({ extensions: new Map() })
    })
    expect(heard).toHaveBeenCalledTimes(2)
    expect(getTerminalTheme(null).background).toBe("#1a1a1a")
    expect(readTerminalColorsChoice()).toBe(THEME_KEY)
    // An extension interface theme landing or leaving re-pushes too (the
    // panel background a following terminal samples may have changed).
    notifyExtensionThemeApplied()
    expect(heard).toHaveBeenCalledTimes(3)
    stop()
    notifyExtensionThemeApplied()
    expect(heard).toHaveBeenCalledTimes(3)

    // Only hex reaches xterm; #rrggbbaa is kept for xterm's own parser.
    expect(
      extensionTerminalColors(
        {
          id: "x",
          title: { en: "X" },
          dark: {
            background: "#ABC",
            selectionBackground: "#7c6fd655",
            red: "rgb(1 2 3)",
            extendedAnsi: "#ffffff",
          },
        },
        true
      )
    ).toEqual({ background: "#aabbcc", selectionBackground: "#7c6fd655" })
  })

  it("lists extension quick messages under string ids", () => {
    showExtensions(dusk())

    const offered = offeredQuickMessages(useExtensionsStore.getState(), "en")
    expect(offered).toEqual([
      {
        id: "ext:acme.dusk:explain",
        title: "Explain",
        content: "Explain this code step by step.",
        extensionTitle: "Dusk",
      },
    ])
    expect(isExtensionQuickMessage(offered[0])).toBe(true)
    const saved: QuickMessage = {
      id: 3,
      title: "Saved",
      content: "x",
      sort_order: 0,
      created_at: "",
      updated_at: "",
    }
    expect(isExtensionQuickMessage(saved)).toBe(false)

    // The composer's hook follows the store.
    const { result } = renderHook(() => useOfferedQuickMessages("en"))
    expect(result.current.map((message) => message.id)).toEqual([
      "ext:acme.dusk:explain",
    ])
    // A live push (a status bar count) leaves the declarations as they are:
    // the same list, not made again.
    const before = result.current
    act(() => {
      useExtensionsStore.setState({ statusBars: new Map(), seq: 99 })
    })
    expect(result.current).toBe(before)
    act(() => {
      useExtensionsStore.setState({ extensions: new Map() })
    })
    expect(result.current).toEqual([])
  })

  it("lists extension automation templates with their own titles and icons", () => {
    const packaged: AutomationTemplateContribution = {
      id: "weekly",
      title: { en: "Weekly digest", ja: "週次ダイジェスト" },
      icon: "media/digest.png",
      prompt: "Write the weekly digest.",
      trigger: "schedule",
      cron: "0 9 * * 5",
    }
    showExtensions(
      dusk({
        media: { "media/digest.png": PNG },
        automationTemplates: [
          ...sample.contributes.automationTemplates,
          packaged,
        ],
      })
    )

    const templates = extensionAutomationTemplates(
      useExtensionsStore.getState(),
      "en"
    )
    expect(
      templates.map(({ id, kind, title, description, icon }) => ({
        id,
        kind,
        title,
        description,
        icon,
      }))
    ).toEqual([
      {
        id: "ext:acme.dusk:daily-summary",
        kind: "extension",
        title: "Daily summary",
        description: "Summarize yesterday's commits.",
        icon: "calendar",
      },
      {
        id: "ext:acme.dusk:weekly",
        kind: "extension",
        title: "Weekly digest",
        description: "",
        icon: "media/digest.png",
      },
    ])
    // Still seeds the editor like a built-in one.
    const draft = templateToDraft(templates[0], {
      name: templates[0].title,
      agentType: "claude_code",
      folderId: null,
    })
    expect(draft.trigger_kind).toBe("manual")
    expect(draft.isolation).toBe("shared_in_root")
    expect(draft.config.display_text).toBe("Summarize yesterday's commits.")
    expect(templates[1].cron).toBe("0 9 * * 5")
    expect(templates[1].isolation).toBe("worktree_per_run")

    const onPick = vi.fn<(template: AutomationTemplate | null) => void>()
    const { container } = render(
      // The provider's props require `children` (a .ts file has no JSX).
      // eslint-disable-next-line react/no-children-prop
      createElement(NextIntlClientProvider, {
        locale: "en",
        messages: MESSAGES,
        children: createElement(TemplateGallery, { onPick }),
      })
    )
    expect(screen.getAllByRole("button")).toHaveLength(
      AUTOMATION_TEMPLATES.length + 1 + 2
    )
    expect(
      container.querySelector('img[data-extension-icon="image"]')
    ).toHaveAttribute("src", PNG)
    expect(screen.getAllByText(fragment.en.fromExtension)).toHaveLength(2)
    fireEvent.click(screen.getByText("Daily summary"))
    expect(onPick).toHaveBeenCalledWith(
      expect.objectContaining({
        kind: "extension",
        id: "ext:acme.dusk:daily-summary",
      })
    )
  })

  it("offers nothing while the switch is off", () => {
    primeExtensionsEnabled(false)
    // Even a store that still held contributions offers none of them.
    useExtensionsStore.setState({
      enabled: false,
      extensions: new Map([[sample.id, dusk()]]),
    })
    const state = useExtensionsStore.getState()
    expect(offeredThemes(state, "en")).toEqual([])
    expect(offeredTerminalThemes(state, "en")).toEqual([])
    expect(offeredQuickMessages(state, "en")).toEqual([])
    expect(extensionAutomationTemplates(state, "en")).toEqual([])

    // Choices made earlier stay, but nothing applies.
    setTerminalColorsChoice(THEME_KEY)
    expect(getTerminalTheme(null).background).toBe("#ffffff")
    localStorage.setItem(STORAGE_KEY_EXTENSION_THEME, THEME_KEY)
    localStorage.setItem(
      STORAGE_KEY_EXTENSION_THEME_CACHE,
      JSON.stringify({
        local: { key: THEME_KEY, light: { background: "#fafafa" }, dark: {} },
      })
    )
    renderAppearance()
    expect(cssVar("background")).toBe("")
    expect(readExtensionThemeCache("local")).toBeNull()
    expect(localStorage.getItem(STORAGE_KEY_EXTENSION_THEME)).toBe(THEME_KEY)
  })

  it("skips cached theme values outside the manifest's literal syntax on the first frame", () => {
    localStorage.setItem("theme", "light")
    localStorage.setItem(STORAGE_KEY_EXTENSION_THEME, THEME_KEY)
    localStorage.setItem(
      STORAGE_KEY_EXTENSION_THEME_CACHE,
      JSON.stringify({
        local: {
          key: THEME_KEY,
          light: {
            primary: "#123456",
            radius: "4px",
            background: "red",
            foreground: "rgb(255, 0, 0)",
            border: "url(https://evil.example/x.png)",
            accent: "color-mix(in oklch, #fff 40%, transparent)",
            card: "#123456; } body { display:none } .x {",
            "not-a-token": "#ffffff",
          },
          dark: {},
        },
      })
    )

    runInitScript()

    expect(cssVar("primary")).toBe("#123456")
    expect(cssVar("radius")).toBe("4px")
    for (const token of [
      "background",
      "foreground",
      "border",
      "accent",
      "card",
      "not-a-token",
    ]) {
      expect(cssVar(token)).toBe("")
    }
    // The same rule, in code.
    expect(isExtensionThemeValue("primary", "oklch(0.7 0.15 260 / 90%)")).toBe(
      true
    )
    expect(isExtensionThemeValue("primary", "rgb(255, 0, 0)")).toBe(false)
    expect(isExtensionThemeValue("radius", "#fff")).toBe(false)
    expect(isExtensionThemeValue("font", "#fff")).toBe(false)
  })

  it("ignores a cached theme of another choice or another backend on the first frame", () => {
    localStorage.setItem("theme", "light")
    localStorage.setItem(STORAGE_KEY_EXTENSION_THEME, THEME_KEY)
    localStorage.setItem(
      STORAGE_KEY_EXTENSION_THEME_CACHE,
      JSON.stringify({
        local: {
          key: "ext:acme.other:x",
          light: { primary: "#111111" },
          dark: {},
        },
        "remote:7": { key: THEME_KEY, light: { primary: "#222222" }, dark: {} },
      })
    )

    runInitScript()
    expect(cssVar("primary")).toBe("")

    document.documentElement.removeAttribute("style")
    window.history.replaceState({}, "", "/?remoteConnectionId=7")
    expect(extensionCacheScope(window.location.search)).toBe("remote:7")
    runInitScript()
    expect(cssVar("primary")).toBe("#222222")
  })

  it("puts the user's own custom tokens over an extension theme", () => {
    localStorage.setItem("theme", "light")
    localStorage.setItem(STORAGE_KEY_EXTENSION_THEME, THEME_KEY)
    localStorage.setItem(
      STORAGE_KEY_EXTENSION_THEME_CACHE,
      JSON.stringify({
        local: {
          key: THEME_KEY,
          light: { primary: "#111111", background: "#fafafa" },
          dark: {},
        },
      })
    )
    localStorage.setItem(
      STORAGE_KEY_CUSTOM_THEME,
      JSON.stringify({ light: { primary: "#222222" }, dark: {} })
    )

    runInitScript()
    expect(cssVar("primary")).toBe("#222222")
    expect(cssVar("background")).toBe("#fafafa")

    // The provider merges the same way (one set of overrides).
    expect(
      mergeTokenOverrides(
        { primary: "#111111", background: "#fafafa" },
        { primary: "#222222" }
      )
    ).toEqual({ primary: "#222222", background: "#fafafa" })
    const own = { primary: "#222222" }
    expect(mergeTokenOverrides({}, own)).toBe(own)
  })

  it("drops the cached theme once the switch is read as off after startup", () => {
    localStorage.setItem(STORAGE_KEY_EXTENSION_THEME, THEME_KEY)
    localStorage.setItem(
      STORAGE_KEY_EXTENSION_THEME_CACHE,
      JSON.stringify({
        local: { key: THEME_KEY, light: { background: "#fafafa" }, dark: {} },
      })
    )
    // The switch is not read yet: the cache stands (first frame kept).
    renderAppearance()
    expect(cssVar("background")).toBe("#fafafa")

    // An in-gate reader learns it is off; the store never changes for that.
    act(() => {
      primeExtensionsEnabled(false)
    })
    expect(cssVar("background")).toBe("")
    expect(readExtensionThemeCache("local")).toBeNull()
    expect(localStorage.getItem(STORAGE_KEY_EXTENSION_THEME)).toBe(THEME_KEY)
  })

  it("keeps the first-paint cache while the snapshot is still on its way", () => {
    primeExtensionsEnabled(true)
    useExtensionsStore.setState({ enabled: true, phase: "loading" })
    expect(
      lookupExtensionTheme(useExtensionsStore.getState(), THEME_KEY, false)
    ).toBe("pending")
    expect(
      lookupExtensionTheme(useExtensionsStore.getState(), null, false)
    ).toBe("absent")
    // The switch turned off in this window settles it as away.
    useExtensionsStore.setState({ enabled: false, phase: "off" })
    expect(
      lookupExtensionTheme(useExtensionsStore.getState(), THEME_KEY, true)
    ).toBe("absent")
  })
})
