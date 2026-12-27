import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it, vi } from "vitest"

import enMessages from "@/i18n/messages/en.json"

import { SourceColorPicker } from "./source-color"

afterEach(cleanup)

function show(value: string | null) {
  const onChange = vi.fn()
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <SourceColorPicker value={value} onChange={onChange} />
    </NextIntlClientProvider>
  )
  return onChange
}
const color = (name: string) => screen.getByRole("radio", { name })
const chosen = () => screen.getByRole("radio", { checked: true })

describe("SourceColorPicker", () => {
  it("has the theme's colours, by the names the theme has for them", () => {
    const onChange = show("violet")
    expect(screen.getAllByRole("radio")).toHaveLength(13)
    expect(chosen()).toBe(color("Violet"))
    fireEvent.click(color("Blue"))
    expect(onChange).toHaveBeenLastCalledWith("blue")
    fireEvent.click(color("No color"))
    expect(onChange).toHaveBeenLastCalledWith(null)
  })

  it("takes what is no theme colour for none", () => {
    show("#0f766e")
    expect(chosen()).toBe(color("No color"))
  })
})
