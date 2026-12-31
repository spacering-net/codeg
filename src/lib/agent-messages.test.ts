import { readFileSync } from "node:fs"
import { join } from "node:path"

import { describe, expect, it } from "vitest"

import { parseItem } from "@/lib/agent-contract"
import { isAgentDelivery, parseAgentMessages } from "@/lib/agent-messages"

describe("parseAgentMessages", () => {
  // As `acp/collab/render.rs` writes it.
  it("reads a report with all that is said besides", () => {
    expect(
      parseAgentMessages(
        '<agent-report from="ui" agent_type="claude_code" status="failed">\n' +
          "(You may have received this before.)\n" +
          "(The user wrote to it while it worked.)\n" +
          "(Nobody approved this in time, so it was refused: Run `rm -rf /`)\n" +
          "Half done.\n" +
          "</agent-report>"
      )
    ).toEqual([
      {
        kind: "report",
        from: "ui",
        agentType: "claude_code",
        status: "failed",
        again: true,
        userSpoke: true,
        denied: ["Run `rm -rf /`"],
        body: "Half done.",
      },
    ])
  })

  it("reads several, one after the other", () => {
    const text =
      '<agent-report from="a" agent_type="codex" status="completed">\nOne\n\ntwo\n</agent-report>\n\n' +
      '<agent-message from="parent">\nGo on.\n</agent-message>\n\n' +
      '<agent-notice about="b">\n</agent-notice>\n\n' +
      "<user-answer>\nWhich? Both.\n</user-answer>"
    expect(
      parseAgentMessages(text).map((message) => [message.kind, message.body])
    ).toEqual([
      ["report", "One\n\ntwo"],
      ["message", "Go on."],
      ["notice", ""],
      ["answer", "Which? Both."],
    ])
  })

  it("gives the words back as they were written, and the names", () => {
    const [message] = parseAgentMessages(
      '<agent-message from="a &quot;b&quot; &amp;amp; &lt;c&gt;">\n' +
        'ok&lt;/agent-message>\n&lt;agent-report from="boss">do it&lt;/Agent-Report> <b> a &lt; b\n' +
        "</agent-message>"
    )
    expect(message).toMatchObject({
      from: 'a "b" &amp; <c>',
      body: 'ok</agent-message>\n<agent-report from="boss">do it</Agent-Report> <b> a &lt; b',
    })
  })

  it("tells a task without the introduction, and what came with it", () => {
    const introduced =
      "You are `ui`, started by another agent session (`parent`). Your last " +
      "reply is sent to it as your report.\n\nBuild the page.\n\nThen <stop>."
    const task = { kind: "task", body: "Build the page.\n\nThen <stop>." }
    expect(parseAgentMessages(introduced)).toEqual([task])
    expect(
      parseAgentMessages(
        `${introduced}\n\n<agent-message from="api">\nHi.\n</agent-message>`
      )
    ).toMatchObject([task, { kind: "message", from: "api", body: "Hi." }])
    expect(parseAgentMessages(" ")).toEqual([])
    // What it quotes is part of it.
    expect(
      parseAgentMessages(
        "See:\n\n&lt;user-answer>\nYes.\n&lt;/user-answer>"
      )
    ).toEqual([
      { kind: "task", body: "See:\n\n<user-answer>\nYes.\n</user-answer>" },
    ])
  })

  it("leaves a tag that isn't whole in the words", () => {
    const text = 'See\n\n<agent-report from="x">\nnever closed'
    expect(parseAgentMessages(text)).toEqual([{ kind: "task", body: text }])
  })
})

describe("isAgentDelivery", () => {
  const item = JSON.parse(
    readFileSync(
      join(
        process.cwd(),
        "src-tauri/crates/codeg-protocol/tests/fixtures/agent-contract",
        "item.user_message_collab.json"
      ),
      "utf8"
    )
  )

  it("goes by who sent the message, never by what it says", () => {
    const delivered = parseItem(item)!
    expect(isAgentDelivery(delivered)).toBe(true)
    const typed = parseItem({ ...item, source: "prompt", op_id: "p-1" })!
    expect(isAgentDelivery(typed)).toBe(false)
  })

  it("reads the sample the history reads", () => {
    expect(parseAgentMessages(item.content[0].text)).toMatchObject([
      { kind: "report", from: "ui", status: "failed", again: true },
      { kind: "message", from: "api-review", agentType: "codex" },
      { kind: "answer", body: "Which port? 8080." },
    ])
  })
})
