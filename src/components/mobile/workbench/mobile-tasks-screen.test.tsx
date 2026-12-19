import { act, fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { beforeEach, describe, expect, it, vi } from "vitest"
import type { ReactNode } from "react"

vi.mock("@/components/tasks/tasks-page", () => ({
  TasksPage: () => <div data-testid="tasks-page" />,
}))
vi.mock("@/components/tasks/tasks-chrome-actions", () => ({
  TasksChromeActions: () => <div data-testid="tasks-actions" />,
}))
vi.mock("@/components/forge/forge-page", () => ({
  ForgePage: ({ tab }: { tab: string }) => (
    <div data-testid="forge-page" data-tab={tab} />
  ),
}))
vi.mock("@/components/forge/forge-chrome-actions", () => ({
  ForgeChromeActions: () => <div data-testid="forge-actions" />,
}))
const pinned = vi.hoisted(() => ({ modes: [] as (string | null)[] }))
vi.mock("@/contexts/tasks-view-context", () => ({
  TasksViewModePin: ({
    mode,
    children,
  }: {
    mode: string | null
    children: ReactNode
  }) => {
    pinned.modes.push(mode)
    return children
  },
}))

import enMessages from "@/i18n/messages/en.json"

import { OverlayHostHiddenProvider } from "@/components/ui/overlay-host-hidden"

import { MobileNavigatorProvider } from "../mobile-navigator"
import { showTodoTasks } from "./mobile-tasks-mode"
import { MobileTasksScreen } from "./mobile-tasks-screen"

const T = enMessages.Mobile.tasks

function tree(hidden: boolean) {
  return (
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <MobileNavigatorProvider>
        <OverlayHostHiddenProvider hidden={hidden}>
          <MobileTasksScreen />
        </OverlayHostHiddenProvider>
      </MobileNavigatorProvider>
    </NextIntlClientProvider>
  )
}

function renderScreen({ hidden = false }: { hidden?: boolean } = {}) {
  return render(tree(hidden))
}

beforeEach(() => {
  pinned.modes = []
  window.localStorage.clear()
  window.history.replaceState(null, "", "/mobile?tab=tasks")
})

describe("MobileTasksScreen", () => {
  it("switches between the to-dos, pull requests and issues by its title", () => {
    renderScreen()
    expect(screen.getByTestId("tasks-page")).toBeTruthy()
    expect(screen.getByTestId("tasks-actions")).toBeTruthy()
    fireEvent.click(screen.getByRole("button", { name: T.modes.todo }))
    fireEvent.click(screen.getByRole("menuitemradio", { name: T.modes.prs }))
    expect(screen.getByTestId("forge-page").dataset.tab).toBe("prs")
    expect(screen.getByTestId("forge-actions")).toBeTruthy()
    expect(screen.queryByTestId("tasks-page")).toBeNull()
    expect(localStorage.getItem("codeg:mobile-tasks-mode")).toBe("prs")
    fireEvent.click(screen.getByRole("button", { name: T.modes.prs }))
    fireEvent.click(screen.getByRole("menuitemradio", { name: T.modes.issues }))
    expect(screen.getByTestId("forge-page").dataset.tab).toBe("issues")
  })

  it("opens on the kind chosen last", () => {
    localStorage.setItem("codeg:mobile-tasks-mode", "issues")
    renderScreen()
    expect(screen.getByTestId("forge-page").dataset.tab).toBe("issues")
  })

  it("pins a phone's page to the list without storing the pick", () => {
    renderScreen()
    expect(pinned.modes[pinned.modes.length - 1]).toBe("list")
  })

  it("goes to the to-do tasks when a task is asked for elsewhere", () => {
    localStorage.setItem("codeg:mobile-tasks-mode", "prs")
    renderScreen()
    expect(screen.getByTestId("forge-page").dataset.tab).toBe("prs")
    act(() => showTodoTasks())
    expect(screen.getByTestId("tasks-page")).toBeTruthy()
    expect(localStorage.getItem("codeg:mobile-tasks-mode")).toBe("todo")
  })
})
