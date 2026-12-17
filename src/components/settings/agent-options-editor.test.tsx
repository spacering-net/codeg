import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it } from "vitest"

import enMessages from "@/i18n/messages/en.json"

import {
  RequiredOptionRow,
  placeModelRow,
  type OptionRow,
} from "./agent-options-editor"

afterEach(() => cleanup())

const ROW = {
  kind: "select",
  id: "effort",
  option: {
    id: "effort",
    name: "Effort",
    description: "How hard it thinks before it answers",
    kind: { type: "select", options: [] },
  },
  groups: [],
  empty: false,
} as unknown as OptionRow

const draw = (hideHint?: boolean) =>
  render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <RequiredOptionRow
        row={ROW}
        value={null}
        onChange={() => {}}
        hideHint={hideHint}
      />
    </NextIntlClientProvider>
  )

const MODELS = Array.from({ length: 60 }, (_, i) => ({
  value: `model-${i}`,
  name: `Model ${i}`,
}))
const MODEL_ROW = {
  kind: "select",
  id: "model",
  option: {
    id: "model",
    name: "Model",
    kind: { type: "select", options: MODELS, current_value: "model-0" },
  },
  groups: [{ key: "all", name: null, options: MODELS }],
  empty: false,
} as unknown as OptionRow

const choice = (id: string, values: string[]): OptionRow =>
  ({
    kind: "select",
    id,
    option: { id, name: id, kind: { type: "select", options: [] } },
    groups: [
      {
        key: "all",
        name: null,
        options: values.map((value) => ({ value, name: value })),
      },
    ],
    empty: values.length === 0,
  }) as unknown as OptionRow

describe("where the model row sits", () => {
  it("leaves a one-value model list in the agent's order", () => {
    const rows = [choice("provider", ["llama", "deepseek"]), choice("model", ["qwen4"])]
    expect(placeModelRow(rows).map((row) => row.id)).toEqual(["provider", "model"])
  })

  it("puts a model list with a real choice first", () => {
    const rows = [choice("effort", ["low", "high"]), choice("model", ["a", "b"])]
    expect(placeModelRow(rows).map((row) => row.id)).toEqual(["model", "effort"])
  })
})

describe("a model list left open", () => {
  // #1463: the page around it renders again while it is open (the personal
  // assistant's on each of its updates) — the list stays where it was
  // scrolled instead of going back to the model picked.
  it("stays where it was scrolled when the page renders again", () => {
    const row = (tick: number) => (
      <NextIntlClientProvider locale="en" messages={enMessages}>
        <span>{tick}</span>
        <RequiredOptionRow
          row={MODEL_ROW}
          value="model-3"
          onChange={() => {}}
        />
      </NextIntlClientProvider>
    )
    const { rerender } = render(row(0))
    fireEvent.keyDown(screen.getByRole("combobox", { name: "Model" }), {
      key: "Enter",
    })
    const viewport = document.querySelector<HTMLElement>(
      "[data-radix-select-viewport]"
    )
    expect(viewport).not.toBeNull()
    viewport!.scrollTop = 900
    rerender(row(1))
    expect(screen.getByRole("listbox")).toBeInTheDocument()
    expect(
      document.querySelector<HTMLElement>("[data-radix-select-viewport]")
    ).toBe(viewport)
    expect(viewport!.scrollTop).toBe(900)
  })
})

describe("an option row", () => {
  it("says what the option is under its name", () => {
    draw()
    expect(screen.getByText("Effort")).toBeInTheDocument()
    expect(
      screen.getByText("How hard it thinks before it answers")
    ).toBeInTheDocument()
  })

  it("shows its name alone where it is to be picked at a glance", () => {
    draw(true)
    expect(screen.getByText("Effort")).toBeInTheDocument()
    expect(
      screen.queryByText("How hard it thinks before it answers")
    ).toBeNull()
  })
})
