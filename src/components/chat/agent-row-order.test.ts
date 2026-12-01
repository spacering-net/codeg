import { describe, expect, it } from "vitest"
import { mergeRowOrder } from "./agent-row-order"
import type { AgentType } from "@/lib/types"

function registry(spec: string): { agent_type: AgentType; enabled: boolean }[] {
  // "a b -x c": one entry per word, `-` marks a disabled agent. The letters
  // stand in for agent types; the merge never looks inside them.
  return spec.split(" ").map((word) => ({
    agent_type: word.replace(/^-/, "") as AgentType,
    enabled: !word.startsWith("-"),
  }))
}

const row = (spec: string) => spec.split(" ") as AgentType[]

describe("mergeRowOrder", () => {
  it("returns null when the drop left the row in its order", () => {
    expect(mergeRowOrder(registry("a b c"), row("a b c"))).toBeNull()
  })

  it("saves the dropped order for a row that shows every agent", () => {
    expect(mergeRowOrder(registry("a b c"), row("c a b"))).toEqual(row("c a b"))
  })

  it("keeps disabled agents in the exact slots they had", () => {
    expect(mergeRowOrder(registry("a -x b -y c"), row("c b a"))).toEqual(
      row("c x b y a")
    )
  })

  it("puts the folded-away agents after the row, in their old order", () => {
    // Row `a b` with `c d` behind the ⋯ button; `b` dragged to the front.
    expect(mergeRowOrder(registry("a b c d"), row("b a"))).toEqual(
      row("b a c d")
    )
  })

  it("saves a pill dropped last before the folded-away agents", () => {
    // `s` is selected but its slot is past the cut, so it sits last on the
    // row: `a b s`, with `c d e` folded away. Dropping `a` at the end must
    // keep it on the row. Putting it into `s`'s old slot, behind `c d e`,
    // would fold it away the moment the drag ended.
    expect(mergeRowOrder(registry("a b c d e s"), row("b s a"))).toEqual(
      row("b s a c d e")
    )
  })

  it("leaves a selected pill past the cut where it was when nothing moved", () => {
    // The row shows `a b s` out of storage order; an aborted drag must not
    // promote `s` ahead of the folded-away agents.
    expect(mergeRowOrder(registry("a b c d e s"), row("a b s"))).toBeNull()
  })

  it("ignores a row agent that was disabled while it was being dragged", () => {
    expect(mergeRowOrder(registry("a -b c"), row("c b a"))).toEqual(
      row("c b a")
    )
    expect(mergeRowOrder(registry("a -b c d"), row("d b a"))).toEqual(
      row("d b a c")
    )
  })
})
