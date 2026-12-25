import { type ReactNode } from "react"
import { render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

/**
 * codex-acp 1.10 moves a shell into the background and NEVER completes the tool
 * call that launched it — the turn ends `end_turn` with the card still
 * `in_progress`, and the process outlives the connection's idea of the turn.
 * The transcript says so with a `background_task` item naming the call as its
 * `tool_call`, so the badge derived from it is the difference between
 * "running detached" and "apparently hung".
 *
 * The badge is deliberately the SAME chip Claude's parsed launch notice gets:
 * one claim, two sources.
 */

vi.mock("@/components/ai-elements/link-safety", () => ({
  FilePathLink: ({ children }: { children: ReactNode }) => (
    <span>{children}</span>
  ),
  useStreamdownLinkSafety: () => ({ enabled: false }),
}))

vi.mock("@/components/ai-elements/code-block", () => ({
  CodeBlock: ({ code }: { code: string }) => <pre>{code}</pre>,
}))

vi.mock("@/components/ai-elements/message", () => ({
  MessageResponse: ({ children }: { children: string }) => (
    <div>{children}</div>
  ),
}))

import { ContentPartsRenderer } from "./content-parts-renderer"
import enMessages from "@/i18n/messages/en.json"
import {
  adaptTimelineTurn,
  type AdaptedContentPart,
} from "@/lib/adapters/ai-elements-adapter"
import type { Item, ItemStatus, TurnSummary } from "@/lib/agent-contract"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"

/** The row's chip with the task id: `background · #<task id>`. */
const badgeWithId = (id: string) =>
  enMessages.Folder.chat.activity.row.background.replace("{id}", id)

const TURN: TurnSummary = { turn_id: "t1", attempt: 1 }
const CALL_ID = "exec-74096479-1a0d-4c6d-bbfa-ae10fce94da2"

/** codex's backgrounded `sleep 400` as the transcript holds it: the call,
 *  still in flight, and — when it was moved — the background task it left. */
function codexBackgroundedExec(
  status: ItemStatus,
  backgrounded: boolean
): Item[] {
  const items: Item[] = [
    {
      id: CALL_ID,
      turn_id: "t1",
      type: "tool_call",
      // Still in flight, and it stays that way — that is the whole problem.
      status,
      name: "exec_command",
      canonical: "shell",
      title: "sleep 400",
      input: { command: "sleep 400", cwd: "/tmp/work" },
      ...(status === "completed" ? { output: "" } : {}),
    },
  ]
  if (backgrounded) {
    items.push({
      id: "bg-1",
      turn_id: "t1",
      type: "background_task",
      status: "in_progress",
      task_id: "bg-1",
      kind: "shell",
      name: "sleep 400",
      tool_call: CALL_ID,
    })
  }
  return items
}

/** The call's part, adapted the way the message list adapts the turn. */
function partOf(items: Item[], live = true): AdaptedContentPart {
  const view: TimelineTurnView = { key: "t1", turn: TURN, items, live }
  const messages = adaptTimelineTurn(view, {
    text: {
      attachedResources: "Attached resources",
      toolCallFailed: "Tool call failed",
      pageHandoffName: () => "page",
    },
  })
  const parts = messages.flatMap((message) => message.content)
  const part = parts.find(
    (p) => p.type === "tool-call" && p.toolCallId === CALL_ID
  )
  if (!part) throw new Error("no part for the call")
  return part
}

function renderPart(part: AdaptedContentPart) {
  return render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <ContentPartsRenderer parts={[part]} role="assistant" />
    </NextIntlClientProvider>
  )
}

describe("command row — a call that left a background task", () => {
  it("badges a codex call that was moved to the background", () => {
    renderPart(partOf(codexBackgroundedExec("in_progress", true)))
    expect(screen.getByText(badgeWithId("bg-1"))).toBeInTheDocument()
  })

  it("keeps the badge once the turn is no longer live", () => {
    // The turn ended with the call still open: the process is still running,
    // so the badge must survive the reply settling.
    renderPart(partOf(codexBackgroundedExec("in_progress", true), false))
    expect(screen.getByText(badgeWithId("bg-1"))).toBeInTheDocument()
  })

  it("leaves an ordinary in-flight command unbadged", () => {
    const { container } = renderPart(
      partOf(codexBackgroundedExec("in_progress", false))
    )
    expect(container.textContent).not.toMatch(/\bbackground\b/)
  })
})

describe("command row — claude's parsed launch badge is unaffected", () => {
  /**
   * The two arms share one badge but not one gate: claude's launch call
   * COMPLETES the moment it hands back the task id, so gating that arm on
   * "unsettled" — as the AIR arm is — would delete a badge that has been correct
   * since it shipped.
   */
  it("badges a settled Bash(run_in_background) launch", () => {
    const { container } = renderPart({
      type: "tool-call",
      toolCallId: "toolu_01",
      toolName: "bash",
      displayTitle: "pnpm dev",
      input: JSON.stringify({ command: "pnpm dev", run_in_background: true }),
      state: "output-available",
      toolStatus: "completed",
      output:
        "Command running in background with ID: bash_1. Output is being " +
        "written to: /tmp/tasks/bash_1.output",
    })
    expect(screen.getByText(badgeWithId("bash_1"))).toBeInTheDocument()
    // The model-facing notice stays in the folded panel.
    expect(container.textContent).not.toContain("Output is being written")
  })

  it("badges a command a steer moved to the background", () => {
    // Claude Code 2.1.286: a steer that lands during a foreground command
    // moves it to the background, and the call completes with this notice in
    // place of output. The row says so in its chip instead of printing the
    // model-facing notice and its temp-file path.
    const { container } = renderPart({
      type: "tool-call",
      toolCallId: "toolu_9be29c6ab1f34a13b8f781",
      toolName: "bash",
      displayTitle: "sleep 10 && echo sleeper-done",
      input: JSON.stringify({
        command: "sleep 10 && echo sleeper-done",
        description: "Sleep ten seconds",
      }),
      state: "output-available",
      toolStatus: "completed",
      output:
        "```console\nCommand was moved to the background (ID: bj0x9uqsf) so " +
        "that a message that arrived while it was running can reach you; it " +
        "was not interrupted. Output is being written to: " +
        "/private/tmp/x/tasks/bj0x9uqsf.output. You will be notified when it " +
        "completes.\n```",
    })
    expect(screen.getByText(badgeWithId("bj0x9uqsf"))).toBeInTheDocument()
    expect(container.textContent).not.toContain("so that a message")
  })
})
