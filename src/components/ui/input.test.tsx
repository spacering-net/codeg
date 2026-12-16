import * as React from "react"
import { describe, expect, it, vi } from "vitest"
import { render } from "@testing-library/react"
import { Input } from "./input"

describe("Input secure-input blur guard", () => {
  it("blurs a focused password input synchronously before unmount detaches it", () => {
    let wasConnectedDuringBlur = false
    const onNativeBlur = vi.fn((event: Event) => {
      wasConnectedDuringBlur = (event.currentTarget as HTMLInputElement)
        .isConnected
    })

    const { container, unmount } = render(
      <Input type="password" aria-label="secret" />
    )
    const input = container.querySelector("input") as HTMLInputElement
    expect(input).toHaveAttribute("type", "password")
    input.addEventListener("blur", onNativeBlur)

    input.focus()
    expect(document.activeElement).toBe(input)

    unmount()
    expect(onNativeBlur).toHaveBeenCalledTimes(1)
    expect(wasConnectedDuringBlur).toBe(true)
    expect(document.activeElement).not.toBe(input)
  })

  it("does not blur a password input on re-render when an inline callback ref changes", () => {
    const onBlur = vi.fn()
    const seen: Array<HTMLInputElement | null> = []

    const { container, rerender } = render(
      <Input
        type="password"
        value="a"
        onChange={() => {}}
        onBlur={onBlur}
        ref={(el) => {
          seen.push(el)
        }}
      />
    )
    const input = container.querySelector("input") as HTMLInputElement
    input.focus()
    expect(document.activeElement).toBe(input)

    rerender(
      <Input
        type="password"
        value="ab"
        onChange={() => {}}
        onBlur={onBlur}
        ref={(el) => {
          seen.push(el)
        }}
      />
    )
    expect(onBlur).not.toHaveBeenCalled()
    expect(document.activeElement).toBe(input)
    expect(seen.includes(input)).toBe(true)
  })

  it("blurs a dynamically masked input when unmounted while type is password", () => {
    const onNativeBlur = vi.fn()
    const { container, rerender, unmount } = render(<Input type="text" />)
    const input = container.querySelector("input") as HTMLInputElement
    input.addEventListener("blur", onNativeBlur)

    rerender(<Input type="password" />)
    input.focus()
    expect(document.activeElement).toBe(input)

    unmount()
    expect(onNativeBlur).toHaveBeenCalledTimes(1)
  })

  it("preserves RefObject forwarding and leaves text inputs untouched", () => {
    const ref = React.createRef<HTMLInputElement>()
    const onNativeBlur = vi.fn()

    const { unmount } = render(<Input ref={ref} type="text" />)
    expect(ref.current).toBeInstanceOf(HTMLInputElement)
    ref.current!.addEventListener("blur", onNativeBlur)

    ref.current!.focus()
    unmount()
    expect(onNativeBlur).not.toHaveBeenCalled()
  })

  it("supports React 19 callback refs returning a cleanup function", () => {
    const cleanup = vi.fn()
    const onNativeBlur = vi.fn()
    let attached: HTMLInputElement | null = null

    const { unmount } = render(
      <Input
        type="password"
        ref={(node) => {
          attached = node
          return cleanup
        }}
      />
    )

    expect(attached).toBeInstanceOf(HTMLInputElement)
    attached!.addEventListener("blur", onNativeBlur)
    attached!.focus()
    expect(document.activeElement).toBe(attached)

    unmount()
    expect(onNativeBlur).toHaveBeenCalledTimes(1)
    expect(cleanup).toHaveBeenCalledTimes(1)
    expect(document.activeElement).not.toBe(attached)
  })
})
