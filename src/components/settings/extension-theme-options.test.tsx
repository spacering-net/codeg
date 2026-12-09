import { render, screen } from "@testing-library/react"
import userEvent from "@testing-library/user-event"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"

const appearance = vi.hoisted(() => ({
  extensionTheme: null as string | null,
  setExtensionTheme: vi.fn(),
  isDarkMode: false,
}))
const setTheme = vi.hoisted(() => vi.fn())
vi.mock("@/hooks/use-appearance", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useAppearance: () => appearance,
}))
vi.mock("next-themes", () => ({ useTheme: () => ({ setTheme }) }))

import fragment from "@/i18n/extensions/U6.json"
import type { ExtensionThemeChoice } from "@/lib/extensions/declarative-contributions"
import { ExtensionThemeOptions } from "./appearance-settings"

const m = fragment.en

function fill(text: string, values: Record<string, string>): string {
  return text.replace(/\{(\w+)\}/g, (whole, name: string) =>
    name in values ? values[name] : whole
  )
}

function choice(
  key: string,
  title: string,
  styles: ExtensionThemeChoice["styles"]
): ExtensionThemeChoice {
  return {
    key,
    title,
    extensionTitle: title,
    swatch: { light: null, dark: null },
    styles,
  }
}

const DUSK = choice("codeg.theme-dusk:dusk", "Dusk", {
  light: false,
  dark: true,
})
const PAPER = choice("acme.paper:paper", "Paper", { light: true, dark: true })

function renderOptions() {
  return render(
    <NextIntlClientProvider
      locale="en"
      messages={{ extensions: { U6: m } } as never}
      onError={() => {}}
    >
      <ExtensionThemeOptions choices={[DUSK, PAPER]} />
    </NextIntlClientProvider>
  )
}

beforeEach(() => {
  appearance.extensionTheme = null
  appearance.isDarkMode = false
  appearance.setExtensionTheme.mockReset()
  setTheme.mockReset()
})

describe("extension theme options", () => {
  it("labels a theme that styles one mode only", () => {
    renderOptions()
    expect(screen.getByRole("button", { name: /Dusk/ })).toHaveTextContent(
      m.darkOnly
    )
    expect(screen.getByRole("button", { name: /Paper/ })).toHaveTextContent(
      m.fromExtension
    )
    // Not chosen: nothing more to say.
    expect(screen.queryByRole("status")).toBeNull()
  })

  it("says a chosen dark-only theme leaves light mode alone and offers dark mode", async () => {
    appearance.extensionTheme = DUSK.key
    const view = renderOptions()

    expect(screen.getByRole("status")).toHaveTextContent(
      fill(m.darkOnlyHint, { title: "Dusk" })
    )
    const user = userEvent.setup()
    await user.click(screen.getByRole("button", { name: m.switchToDark }))
    expect(setTheme).toHaveBeenCalledWith("dark")
    view.unmount()

    // In dark mode it is in use: no hint.
    appearance.isDarkMode = true
    renderOptions()
    expect(screen.queryByRole("status")).toBeNull()
  })
})
