import { cleanup, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { afterEach, describe, expect, it } from "vitest"

import enMessages from "@/i18n/messages/en.json"

import {
  buildOptionRows,
  modelScopeRows,
  RequiredOptionRow,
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

describe("the rows of a snapshot", () => {
  const vocabulary = {
    modes: <T,>(modes: T) => modes,
    configOption: <T,>(option: T) => option,
  } as unknown as Parameters<typeof buildOptionRows>[1]
  const option = (id: string, category: string | null) => ({
    id,
    name: id,
    description: null,
    category,
    kind: {
      type: "select" as const,
      current_value: "a",
      options: [{ value: "a", name: "A", description: null }],
      groups: [],
    },
  })
  const ids = (config_options: ReturnType<typeof option>[]) =>
    buildOptionRows(
      {
        modes: null,
        config_options,
        available_commands: [],
        unapplied_config_ids: [],
      },
      vocabulary
    ).map((row) => row.id)

  it("puts the model ahead of what the agent lists before it", () => {
    expect(
      ids([
        option("mode", "mode"),
        option("effort", "thought_level"),
        option("model", "model"),
        option("fast", null),
      ])
    ).toEqual(["model", "mode", "effort", "fast"])
  })

  // #1504: goose re-lists `model` for the `provider` it lists first.
  it("keeps what the model list hangs off ahead of it", () => {
    const rows = [
      option("provider", null),
      option("mode", "mode"),
      option("model", "model"),
      option("thinking_effort", null),
    ]
    expect(ids(rows)).toEqual(["provider", "model", "mode", "thinking_effort"])
    expect(
      modelScopeRows(
        buildOptionRows(
          {
            modes: null,
            config_options: rows,
            available_commands: [],
            unapplied_config_ids: [],
          },
          vocabulary
        )
      ).map((row) => row.id)
    ).toEqual(["provider"])
  })
})
