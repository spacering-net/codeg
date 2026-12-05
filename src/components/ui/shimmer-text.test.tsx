import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import { render, screen } from "@testing-library/react"
import postcss, { type AtRule, type Rule } from "postcss"
import { describe, expect, it } from "vitest"

import { ShimmerLight, ShimmerText } from "./shimmer-text"

describe("ShimmerText", () => {
  it("holds its words once, the light's copy generated from them", () => {
    render(
      <ShimmerText active className="truncate" title="Running">
        Running
      </ShimmerText>
    )
    const label = screen.getByText("Running")
    expect(label.tagName).toBe("SPAN")
    expect(label).toHaveClass("truncate", "activity-shimmer")
    expect(label).toHaveAttribute("title", "Running")
    // Nothing doubled to read, select, copy or find: the copy is `::before`.
    expect(label.textContent).toBe("Running")
    const light = label.querySelector(".activity-shimmer-light")!
    expect(light).toHaveAttribute("aria-hidden", "true")
    expect(light).toHaveAttribute("data-text", "Running")
    expect(light.childNodes).toHaveLength(0)
  })

  it("is the span it wraps when not live, and the same element either way", () => {
    const view = render(
      <ShimmerText active={false} className="text-activity-secondary">
        Command
      </ShimmerText>
    )
    const label = screen.getByText("Command")
    expect(label).not.toHaveClass("activity-shimmer")
    expect(label.querySelector(".activity-shimmer-light")).toBeNull()

    view.rerender(
      <ShimmerText active className="text-activity-secondary">
        Command
      </ShimmerText>
    )
    expect(screen.getByText("Command")).toBe(label)
    expect(label).toHaveClass("activity-shimmer")
    expect(label.querySelector(".activity-shimmer-light")).not.toBeNull()

    view.rerender(
      <ShimmerText active={false} className="text-activity-secondary">
        Command
      </ShimmerText>
    )
    expect(screen.getByText("Command")).toBe(label)
    expect(label.querySelector(".activity-shimmer-light")).toBeNull()
  })

  it("holds its light still when asked", () => {
    // A label outside the chat's motion scope, with the chat's animations off.
    const view = render(
      <ShimmerText active still>
        Working
      </ShimmerText>
    )
    const light = view.container.querySelector(".activity-shimmer-light")!
    expect(light).toHaveAttribute("data-still", "")
    view.rerender(<ShimmerText active>Working</ShimmerText>)
    expect(light).not.toHaveAttribute("data-still")
  })

  it("is made afresh for new words, and kept while they stay", () => {
    // WebKit sends the copy's animation again at the label's new width when
    // its `content` changes, but not the light's: the two stop cancelling and
    // the copy drifts off the words. A new light starts both together.
    const view = render(<ShimmerLight text="Reading a.ts" />)
    const light = view.container.firstElementChild!
    view.rerender(<ShimmerLight text="Reading a.ts" />)
    expect(view.container.firstElementChild).toBe(light)
    view.rerender(<ShimmerLight text="Reading b.ts" />)
    const next = view.container.firstElementChild!
    expect(next).not.toBe(light)
    expect(next).toHaveAttribute("data-text", "Reading b.ts")
  })
})

describe("globals.css: the shimmer runs on the compositor", () => {
  const css = postcss.parse(
    readFileSync(resolve(process.cwd(), "src/app/globals.css"), "utf8")
  )
  // The rule as it stands for everyone: top level, not a media query's.
  const rule = (selector: string) => {
    let found: Rule | undefined
    css.each((node) => {
      if (node.type === "rule" && node.selector === selector) found = node
    })
    return found!
  }
  const decl = (selector: string, prop: string) => {
    let value: string | undefined
    rule(selector).walkDecls(prop, (d) => {
      value = d.value
    })
    return value
  }
  const keyframes = (name: string) => {
    let found: AtRule | undefined
    css.walkAtRules("keyframes", (at) => {
      if (at.params === name) found = at
    })
    const steps: Record<string, Record<string, string>> = {}
    found!.walkRules((step) => {
      steps[step.selector] = {}
      step.walkDecls((d) => {
        steps[step.selector]![d.prop] = d.value
      })
    })
    return steps
  }

  it("moves its light and copy by transforms alone", () => {
    // A transform is the one thing both engines animate off the main thread;
    // a background, colour or mask moving would restyle and repaint the
    // label every frame for as long as the step runs.
    for (const name of ["activity-shimmer-light", "activity-shimmer-copy"]) {
      for (const step of Object.values(keyframes(name))) {
        expect(Object.keys(step)).toEqual(["transform"])
      }
    }
    expect(decl(".activity-shimmer-light", "animation")).toMatch(
      /^activity-shimmer-light\b/
    )
    expect(decl(".activity-shimmer-light::before", "animation")).toMatch(
      /^activity-shimmer-copy\b/
    )
  })

  it("keeps the copy on the label: equal and opposite, over the same box", () => {
    // WebKit resolves a percentage translate against the box's pixel-snapped
    // size: the light and its copy must be the same box for their travels to
    // cancel, and travel the same percentage the opposite way.
    const light = keyframes("activity-shimmer-light")
    const copy = keyframes("activity-shimmer-copy")
    const negate = (t: string) =>
      t.replace(/translateX\((-?)([\d.]+%)\)/, (_, sign: string, n: string) =>
        sign ? `translateX(${n})` : `translateX(-${n})`
      )
    expect(copy.from!.transform).toBe(negate(light.from!.transform!))
    expect(copy.to!.transform).toBe(negate(light.to!.transform!))
    // At rest (animations off) each sits where its turn starts.
    expect(decl(".activity-shimmer-light", "transform")).toBe(
      light.from!.transform
    )
    expect(decl(".activity-shimmer-light::before", "transform")).toBe(
      copy.from!.transform
    )
    for (const selector of [
      ".activity-shimmer-light",
      ".activity-shimmer-light::before",
    ]) {
      expect(decl(selector, "left")).toBe("0")
      expect(decl(selector, "width")).toBe("100%")
    }
  })
})
