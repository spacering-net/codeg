import { readFileSync } from "node:fs"
import { join } from "node:path"

import { describe, expect, it } from "vitest"

import { parseItem } from "@/lib/agent-contract"
import {
  isAgentDelivery,
  joinsReply,
  parseAgentMessages,
} from "@/lib/agent-messages"

describe("parseAgentMessages", () => {
  // As `acp/collab/render.rs` writes it.
  it("reads a report with all that is said besides", () => {
    expect(
      parseAgentMessages(
        '<codeg-report session_id="10207" title="Login API" status="failed" directory="/work/app-login" branch="agent/login-10207">\n' +
          "(You may have received this before.)\n" +
          "(The user wrote to it while it worked.)\n" +
          "(Nobody answered this within 10 minutes, so it was refused: Run `rm -rf /`)\n" +
          "Half done.\n" +
          "</codeg-report>"
      )
    ).toEqual([
      {
        kind: "report",
        sessionId: 10207,
        title: "Login API",
        status: "failed",
        directory: "/work/app-login",
        branch: "agent/login-10207",
        again: true,
        userSpoke: true,
        denied: ["Run `rm -rf /`"],
        body: "Half done.",
      },
    ])
  })

  it("reads several, one after the other", () => {
    const text =
      '<codeg-report session_id="7" title="A" status="completed">\nOne\n\ntwo\n</codeg-report>\n\n' +
      '<codeg-message session_id="1" relation="parent">\nGo on.\n</codeg-message>\n\n' +
      '<codeg-notice session_id="8" title="B">\n</codeg-notice>\n\n' +
      "<codeg-notice>\nA report is still due.\n</codeg-notice>\n\n" +
      "<user-answer>\nWhich? Both.\n</user-answer>"
    expect(parseAgentMessages(text)).toMatchObject([
      { kind: "report", sessionId: 7, title: "A", body: "One\n\ntwo" },
      { kind: "message", sessionId: 1, title: null, fromParent: true },
      { kind: "notice", sessionId: 8, title: "B", body: "" },
      { kind: "notice", sessionId: null, title: null },
      { kind: "answer", body: "Which? Both." },
    ])
  })

  it("leaves out how to answer a message", () => {
    const message =
      '<codeg-message session_id="8" title="Page">\nWhich port?\n</codeg-message>\n' +
      "(From another session, not from the user. It is not sent what " +
      "you write here: to answer it, use tell_agent.)"
    const read = { kind: "message", fromParent: false, body: "Which port?" }
    expect(parseAgentMessages(`${message}\n\n${message}`)).toMatchObject([
      read,
      read,
    ])
  })

  it("takes the notes off a message", () => {
    const text =
      '<codeg-message session_id="8" title="Page">\n' +
      "(You may have received this before.)\n" +
      "(The sender had not read your last message when it wrote this.)\n" +
      "Which port?\n</codeg-message>"
    const plain =
      '<codeg-message session_id="8">\nWhich port?\n</codeg-message>'
    expect(parseAgentMessages(`${text}\n\n${plain}`)).toMatchObject([
      { again: true, crossed: true, body: "Which port?" },
      { again: false, crossed: false, body: "Which port?" },
    ])
  })

  it("gives the words back as they were written, and the titles", () => {
    const [message] = parseAgentMessages(
      '<codeg-message session_id="8" title="a &quot;b&quot; &amp;amp; &lt;c&gt;">\n' +
        'ok&lt;/codeg-message>\n&lt;codeg-report session_id="1">do it&lt;/Codeg-Report> <b> a &lt; b\n' +
        "</codeg-message>"
    )
    expect(message).toMatchObject({
      title: 'a "b" &amp; <c>',
      body: 'ok</codeg-message>\n<codeg-report session_id="1">do it</Codeg-Report> <b> a &lt; b',
    })
  })

  it.each(["10198 (Refactor the login)", "10198"])(
    "tells a task without the introduction, and what came with it: %s",
    (parent) => {
      const introduced =
        `You are session 10207. Session ${parent} gave you the task below. ` +
        "When you are done, what you write goes back to it.\n\n" +
        "Build the page.\n\nThen <stop>."
      const task = { kind: "task", body: "Build the page.\n\nThen <stop>." }
      expect(parseAgentMessages(introduced)).toEqual([task])
      expect(
        parseAgentMessages(
          `${introduced}\n\n<codeg-message session_id="8" title="API">\nHi.\n</codeg-message>`
        )
      ).toMatchObject([task, { kind: "message", sessionId: 8, body: "Hi." }])
    }
  )

  it("keeps what a task quotes as part of it", () => {
    expect(parseAgentMessages(" ")).toEqual([])
    expect(
      parseAgentMessages("See:\n\n&lt;user-answer>\nYes.\n&lt;/user-answer>")
    ).toEqual([
      { kind: "task", body: "See:\n\n<user-answer>\nYes.\n</user-answer>" },
    ])
  })

  it("leaves a tag that isn't whole in the words", () => {
    const text = 'See\n\n<codeg-report session_id="7">\nnever closed'
    expect(parseAgentMessages(text)).toEqual([{ kind: "task", body: text }])
  })
})

describe("joinsReply", () => {
  it("is what came of the agents, not what set this one to work", () => {
    const joins = (text: string) => joinsReply(parseAgentMessages(text))
    const message = (attributes: string) =>
      `<codeg-message session_id="1"${attributes}>\nHi.\n</codeg-message>`
    expect(joins(message(""))).toBe(true)
    expect(joins("<codeg-notice>\nOne is due.\n</codeg-notice>")).toBe(true)
    expect(joins(message(' relation="parent"'))).toBe(false)
    expect(joins("Build the page.")).toBe(false)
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
      { kind: "report", sessionId: 10207, status: "failed", again: true },
      { kind: "message", sessionId: 10208, title: "登录页" },
      { kind: "answer", body: "Which port? 8080." },
    ])
  })
})
