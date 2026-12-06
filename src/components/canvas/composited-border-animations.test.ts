import { readFileSync } from "node:fs"
import { resolve } from "node:path"
import { describe, expect, it } from "vitest"

function readText(relPath: string): string {
  return readFileSync(resolve(process.cwd(), relPath), "utf8")
}

function keyframeBlock(css: string, name: string): string {
  const rx = new RegExp(`@keyframes\\s+${name}\\s*\\{([\\s\\S]*?)\\n\\}`)
  const match = css.match(rx)
  expect(match, `@keyframes ${name} missing in globals.css`).not.toBeNull()
  return match![1]
}

describe("composited border and halo animations", () => {
  it("drives codeg-composer-flow with a composited transform, never an @property conic angle", () => {
    const css = readText("src/app/globals.css")
    expect(css).not.toContain("@property --codeg-flow-angle")

    const kf = keyframeBlock(css, "codeg-composer-flow")
    expect(kf).toContain("transform:")
    expect(kf).not.toContain("--codeg-flow-angle")
    expect(css).toContain(
      ".codeg-composer-flow:focus-within > .codeg-composer-flow-ring"
    )

    const composer = readText("src/components/chat/message-input.tsx")
    expect(composer).toContain('className="codeg-composer-flow-ring"')
  })

  it("drives canvas-breathe with opacity only, never box-shadow", () => {
    const css = readText("src/app/globals.css")
    const kf = keyframeBlock(css, "canvas-breathe")
    expect(kf).toContain("opacity:")
    expect(kf).not.toContain("box-shadow")
    expect(css).toContain(".canvas-breathe-ring")

    const card = readText(
      "src/components/canvas/nodes/conversation-card-node.tsx"
    )
    expect(card).toContain("canvas-breathe-ring")
    expect(card).not.toContain("[animation:canvas-breathe")
  })
})
