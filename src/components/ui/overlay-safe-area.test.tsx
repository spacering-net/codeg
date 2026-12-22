import { render, screen } from "@testing-library/react"
import { beforeEach, describe, expect, it, vi } from "vitest"

const contentProps = vi.hoisted(() => ({
  seen: [] as { collisionBoundary?: unknown }[],
}))
vi.mock("radix-ui", async (importOriginal) => {
  const radix = await importOriginal<typeof import("radix-ui")>()
  return {
    ...radix,
    Popover: {
      ...radix.Popover,
      Content: (props: { collisionBoundary?: unknown }) => {
        contentProps.seen.push(props)
        return <div data-testid="content" />
      },
    },
  }
})

import { OverlaySafeAreaProvider } from "@/components/ui/overlay-safe-area"
import { Popover, PopoverContent } from "@/components/ui/popover"

const popover = (
  <Popover open>
    <PopoverContent />
  </Popover>
)

const lastBoundary = () =>
  contentProps.seen[contentProps.seen.length - 1]?.collisionBoundary

beforeEach(() => {
  contentProps.seen = []
})

describe("OverlaySafeAreaProvider", () => {
  it("keeps a popover inside the box clear of the notch", () => {
    render(<OverlaySafeAreaProvider>{popover}</OverlaySafeAreaProvider>)
    const box = document.querySelector('[data-slot="overlay-safe-area"]')
    expect(box).toHaveClass("fixed", "top-[var(--safe-top)]")
    expect(lastBoundary()).toBe(box)
  })

  it("leaves a popover to the viewport everywhere else", () => {
    render(popover)
    expect(screen.getByTestId("content")).toBeInTheDocument()
    // `null` would count as a boundary to Radix.
    expect(lastBoundary()).toBeUndefined()
  })
})
