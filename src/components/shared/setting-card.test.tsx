import { render, screen } from "@testing-library/react"
import type { ReactNode } from "react"
import { describe, expect, it } from "vitest"

import {
  SettingCard,
  SettingGroup,
  SettingRow,
} from "@/components/shared/setting-card"
import { SettingsSection } from "@/components/shared/settings-section"
import { MobileUiProvider } from "@/contexts/mobile-ui-context"

/**
 * The row grammar every settings page shares: title on the left, a compact
 * control pinned right. The phone UI (`/mobile`, `MobileUiProvider`) is too
 * narrow for a `w-52` select beside a title, so there a field (select, input,
 * text area) goes under the text at full width, while a switch or a button
 * keeps its place at the end of the title's line. Pinned here by class,
 * because jsdom has no layout — and because the desktop's row is meant to
 * stay exactly what it was: 34 call sites share it.
 */

function controlWrapperOf(testId: string): HTMLElement {
  return screen.getByTestId(testId).parentElement as HTMLElement
}

function rowOf(testId: string): HTMLElement {
  return controlWrapperOf(testId).parentElement as HTMLElement
}

function textOf(testId: string): HTMLElement {
  return rowOf(testId).firstElementChild as HTMLElement
}

const desktop = (node: ReactNode) => node
const phone = (node: ReactNode) => <MobileUiProvider>{node}</MobileUiProvider>

function renderRow(wrap: (node: ReactNode) => ReactNode) {
  return render(
    <>
      {wrap(
        <SettingCard>
          <SettingRow
            title="Theme"
            description="How the app looks"
            control={<input data-testid="row-control" className="w-52" />}
          />
        </SettingCard>
      )}
    </>
  )
}

function renderSection(
  wrap: (node: ReactNode) => ReactNode,
  collapsible?: boolean
) {
  return render(
    <>
      {wrap(
        <SettingsSection
          title="Language"
          collapsible={collapsible}
          open={collapsible ? true : undefined}
          control={<input data-testid="section-control" className="w-52" />}
        >
          {collapsible ? <p>body</p> : null}
        </SettingsSection>
      )}
    </>
  )
}

/** The phone's own classes: a field under the text at full width, anything
 *  else at the end of the title's line. */
function expectPhoneStacking(testId: string) {
  const wrapper = controlWrapperOf(testId)
  expect(wrapper).toHaveClass(
    "ms-auto",
    "has-[>[role=combobox]]:basis-full",
    "[&>[role=combobox]]:w-full",
    "has-[>input:not([aria-hidden])]:basis-full",
    "[&>input:not([aria-hidden])]:w-full"
  )
  expect(rowOf(testId)).toHaveClass("flex-wrap")
  expect(textOf(testId)).toHaveClass("flex-[1_1_10rem]")
}

describe("SettingRow", () => {
  it("keeps the desktop row exactly as it was", () => {
    renderRow(desktop)
    expect(controlWrapperOf("row-control").className).toBe("shrink-0")
    expect(rowOf("row-control").className).toBe(
      "flex justify-between gap-3 items-start"
    )
    expect(textOf("row-control").className).toBe("flex min-w-0 flex-col gap-1")
  })

  it("puts a field under the text, full width, in the phone UI", () => {
    renderRow(phone)
    expectPhoneStacking("row-control")
  })
})

describe("SettingsSection", () => {
  it("keeps the desktop heading row exactly as it was", () => {
    renderSection(desktop)
    expect(controlWrapperOf("section-control").className).toBe("shrink-0")
    expect(rowOf("section-control").className).toBe(
      "flex justify-between gap-3 items-center"
    )
    expect(textOf("section-control").className).toBe("min-w-0 space-y-1")
  })

  it("keeps the desktop collapsible heading row exactly as it was", () => {
    renderSection(desktop, true)
    expect(controlWrapperOf("section-control").className).toBe(
      "relative shrink-0"
    )
    expect(rowOf("section-control")).not.toHaveClass("flex-wrap")
    expect(textOf("section-control").className).toBe("min-w-0 flex-1 space-y-1")
  })

  it("stacks a field under the heading in the phone UI", () => {
    renderSection(phone)
    expectPhoneStacking("section-control")
  })

  it("stacks a collapsible section's field too", () => {
    renderSection(phone, true)
    expectPhoneStacking("section-control")
    expect(controlWrapperOf("section-control")).toHaveClass("relative")
  })
})

describe("SettingGroup", () => {
  it("has its title, explanation and control over what is in it", () => {
    render(
      <SettingGroup
        title="Rules"
        description="How one is picked"
        control={<button type="button">Reset</button>}
      >
        <p>Content</p>
      </SettingGroup>
    )
    const heading = screen.getByRole("heading", { level: 3, name: "Rules" })
    const head = heading.parentElement!.parentElement!
    expect(head).toContainElement(screen.getByText("How one is picked"))
    expect(head).toContainElement(screen.getByRole("button", { name: "Reset" }))
    expect(head.nextElementSibling).toBe(screen.getByText("Content"))
  })

  it("starts with the explanation where there is no title", () => {
    render(
      <SettingGroup
        description="What it needs"
        control={<button type="button">Diagnose</button>}
      />
    )
    expect(screen.queryByRole("heading")).toBeNull()
    expect(screen.getByText("What it needs").parentElement).toContainElement(
      screen.getByRole("button", { name: "Diagnose" })
    )
  })
})

describe("an explanation below", () => {
  const row = (
    <SettingRow
      title="Theme"
      description="How the app looks"
      descriptionBelow
      control={<input data-testid="row-control" />}
    />
  )

  it("has the row's whole width on the desktop", () => {
    render(row)
    expect(rowOf("row-control")).not.toHaveTextContent("How the app looks")
    expect(rowOf("row-control").nextElementSibling).toHaveTextContent(
      "How the app looks"
    )
  })

  it("stays with the title on the phone, over the control", () => {
    render(phone(row))
    expect(textOf("row-control")).toHaveTextContent("How the app looks")
  })
})
