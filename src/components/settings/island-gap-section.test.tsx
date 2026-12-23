import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, beforeEach, describe, expect, it } from "vitest"

import { IslandGapSection } from "./island-gap-section"
import { AppearanceProvider } from "@/components/appearance-provider"
import enMessages from "@/i18n/messages/en.json"
import { STORAGE_KEY_ISLAND_GAP } from "@/lib/appearance-script"

function renderSection() {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <AppearanceProvider>
        <IslandGapSection />
      </AppearanceProvider>
    </NextIntlClientProvider>
  )
}

const option = (name: "Compact" | "Medium" | "Roomy") =>
  screen.getByRole("radio", { name })
const gapAttr = () => document.documentElement.getAttribute("data-island-gap")

beforeEach(() => {
  localStorage.clear()
  document.documentElement.removeAttribute("data-island-gap")
})

afterEach(() => {
  document.documentElement.removeAttribute("data-island-gap")
})

describe("IslandGapSection", () => {
  it("starts on medium with nothing stored", () => {
    renderSection()
    expect(option("Medium")).toHaveAttribute("aria-checked", "true")
    expect(option("Compact")).toHaveAttribute("aria-checked", "false")
    expect(option("Roomy")).toHaveAttribute("aria-checked", "false")
    expect(gapAttr()).toBeNull()
  })

  it("shows the stored gap", () => {
    localStorage.setItem(STORAGE_KEY_ISLAND_GAP, "roomy")
    renderSection()
    expect(option("Roomy")).toHaveAttribute("aria-checked", "true")
    expect(gapAttr()).toBe("roomy")
  })

  it("persists a choice and applies it to <html>", () => {
    renderSection()

    fireEvent.click(option("Roomy"))
    expect(localStorage.getItem(STORAGE_KEY_ISLAND_GAP)).toBe("roomy")
    expect(gapAttr()).toBe("roomy")
    expect(option("Roomy")).toHaveAttribute("aria-checked", "true")

    fireEvent.click(option("Compact"))
    expect(localStorage.getItem(STORAGE_KEY_ISLAND_GAP)).toBe("compact")
    expect(gapAttr()).toBe("compact")

    fireEvent.click(option("Medium"))
    expect(localStorage.getItem(STORAGE_KEY_ISLAND_GAP)).toBe("medium")
    expect(gapAttr()).toBeNull()
  })

  it("keeps the gap when the pressed option is clicked again", () => {
    renderSection()
    fireEvent.click(option("Medium"))
    expect(option("Medium")).toHaveAttribute("aria-checked", "true")
    expect(localStorage.getItem(STORAGE_KEY_ISLAND_GAP)).toBeNull()
  })

  it("follows a change made in another window", () => {
    renderSection()

    act(() => {
      localStorage.setItem(STORAGE_KEY_ISLAND_GAP, "roomy")
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: STORAGE_KEY_ISLAND_GAP,
          newValue: "roomy",
        })
      )
    })
    expect(option("Roomy")).toHaveAttribute("aria-checked", "true")
    expect(gapAttr()).toBe("roomy")

    // An unknown value falls back to medium.
    act(() => {
      localStorage.setItem(STORAGE_KEY_ISLAND_GAP, "wide")
      window.dispatchEvent(
        new StorageEvent("storage", {
          key: STORAGE_KEY_ISLAND_GAP,
          newValue: "wide",
        })
      )
    })
    expect(option("Medium")).toHaveAttribute("aria-checked", "true")
    expect(gapAttr()).toBeNull()
  })
})
