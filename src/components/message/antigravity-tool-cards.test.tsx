import { type ReactNode } from "react"
import { fireEvent, render, screen } from "@testing-library/react"
import { NextIntlClientProvider } from "next-intl"
import { describe, expect, it, vi } from "vitest"

/**
 * Antigravity's terminal and MCP tool calls, on both the live and the reload
 * path.
 *
 * Both once landed on the generic tool shell. The terminal card, because
 * neither spelling of its arguments (`command_line` live, PascalCase
 * `CommandLine` in the trajectory and in permission frames) was a command key,
 * and its live *title* is the command string itself — so the card was named
 * "pnpm build" with the `{combinedOutput, exitCode, formatted_output, …}`
 * rawOutput rendered as a JSON tree. The MCP calls, because Antigravity routes
 * every one of them through a `call_mcp_tool` sentinel whose real identity
 * lives inside a PascalCase envelope — five delegation calls all rendered as
 * "call_mcp_tool: codeg-mcp".
 *
 * The wire shapes below are copied from a real session
 * (`tools.py::unwrap_mcp_tool_call`, `server.py::_exec_tool_raw_output`).
 */

vi.mock("@/components/ai-elements/link-safety", () => ({
  FilePathLink: ({
    filePath,
    children,
  }: {
    filePath: string
    children: ReactNode
  }) => <button data-path={filePath}>{children}</button>,
  useStreamdownLinkSafety: () => ({ enabled: false }),
}))

vi.mock("@/components/ai-elements/message", () => ({
  MessageResponse: ({ children }: { children: string }) => (
    <div>{children}</div>
  ),
}))

import { ContentPartsRenderer } from "./content-parts-renderer"
import {
  StaticConnectionStoreProvider,
  type ConnectionStoreApi,
} from "@/contexts/acp-connections-context"
import { EMPTY_ATTENTION_INDEX } from "@/lib/conversation-attention"
import {
  StaticDelegationProvider,
  type DelegationContextValue,
} from "@/contexts/delegation-context"
import enMessages from "@/i18n/messages/en.json"
import {
  adaptTimelineTurn,
  type AdaptedContentPart,
} from "@/lib/adapters/ai-elements-adapter"
import type { Item } from "@/lib/agent-contract"
import { parseInput as parseDelegationInput } from "@/lib/delegation-card"
import {
  normalizeToolName,
  toolRenderName,
} from "@/lib/tool-call-normalization"
import type { TimelineTurnView } from "@/stores/conversation-runtime/shape"

// The delegation row reads its binding from the delegation provider and the
// child's live state from the connections store; outside the workspace tree
// both are empty — what is under test is WHICH row the tool call reaches.
const STORE: ConnectionStoreApi = {
  getConnection: () => undefined,
  getConnectPending: () => undefined,
  getConnectError: () => undefined,
  getActiveKey: () => null,
  subscribeKey: () => () => {},
  subscribeActiveKey: () => () => {},
  getAttention: () => EMPTY_ATTENTION_INDEX,
  subscribeAttention: () => () => {},
}
const DELEGATION: DelegationContextValue = {
  findByParentToolUseId: () => undefined,
  findByChildConversationId: () => undefined,
  findByTaskId: () => undefined,
  bindingsForParent: () => [],
}

function renderParts(parts: AdaptedContentPart[]) {
  const result = render(
    <NextIntlClientProvider locale="en" messages={enMessages}>
      <StaticConnectionStoreProvider store={STORE}>
        <StaticDelegationProvider value={DELEGATION}>
          <ContentPartsRenderer parts={parts} role="assistant" />
        </StaticDelegationProvider>
      </StaticConnectionStoreProvider>
    </NextIntlClientProvider>
  )
  const toggles = screen.queryAllByRole("button")
  if (toggles.length > 0) fireEvent.click(toggles[0])
  return result
}

/** The parts a turn holding these items draws, adapted the way the message
 *  list adapts it. */
function partsOf(items: Item[]): AdaptedContentPart[] {
  const view: TimelineTurnView = {
    key: "t1",
    turn: { turn_id: "t1", attempt: 1 },
    items,
    live: false,
  }
  return adaptTimelineTurn(view, {
    text: {
      attachedResources: "Attached resources",
      toolCallFailed: "Tool call failed",
      pageHandoffName: () => "page",
    },
  }).flatMap((message) => message.content)
}

const BUILD_OUTPUT =
  "$ next build\n⚠ Warning: Next.js inferred your workspace root\n▲ Next.js 16.1.7\n"

describe("Antigravity run_command renders as a terminal", () => {
  /** agy's terminal call as the transcript holds it: the tool's own name,
   *  its argument envelope verbatim, and the `shell` family the backend
   *  gave it. */
  const terminalCall = (
    name: string,
    input: Record<string, unknown>,
    output: string
  ): Item => ({
    id: "call_3080861",
    turn_id: "t1",
    type: "tool_call",
    status: "completed",
    name,
    canonical: "shell",
    input,
    output,
  })

  it("reads the trajectory's PascalCase arguments", () => {
    // What `parsers/antigravity.rs` stores: the tool's own name plus the
    // model's argument envelope, verbatim.
    const { container } = renderParts(
      partsOf([
        terminalCall(
          "run_command",
          {
            CommandLine: "pnpm build",
            Cwd: "/Users/x/work/my-app",
            WaitMsBeforeAsync: 10000,
            toolAction: "Running pnpm build",
            toolSummary: "Build project",
          },
          `$ pnpm build\n${BUILD_OUTPUT}`
        ),
      ])
    )

    expect(screen.getByText("pnpm build")).toBeInTheDocument()
    expect(container.textContent).toContain("Next.js 16.1.7")
    // The parser already prints the `$ <command>` prompt line; the renderer
    // must not print a second one on top of it.
    expect(container.textContent).not.toContain("$ pnpm build\n$ pnpm build")
    // The argument dump the card used to be.
    expect(container.textContent).not.toContain("WaitMsBeforeAsync")
  })

  it("reads the live snake_case arguments and unwraps the rawOutput", () => {
    // The live shape: `command_line`/`working_dir` in, and the six-key
    // camelCase+snake_case result dict `_exec_tool_raw_output` builds out
    // (the duplicate keys are upstream's, "needed for Jetbrains").
    const { container } = renderParts(
      partsOf([
        terminalCall(
          "bash",
          {
            command_line: "pnpm build",
            working_dir: "/Users/x/work/my-app",
          },
          JSON.stringify({
            commandLine: "pnpm build",
            workingDir: "/Users/x/work/my-app",
            exitCode: 0,
            exit_code: 0,
            combinedOutput: BUILD_OUTPUT,
            formatted_output: BUILD_OUTPUT,
          })
        ),
      ])
    )

    expect(screen.getByText("pnpm build")).toBeInTheDocument()
    expect(container.textContent).toContain("Next.js 16.1.7")
    // The JSON tree this card used to render.
    expect(container.textContent).not.toContain("combinedOutput")
    expect(container.textContent).not.toContain("formatted_output")
  })
})

describe("Antigravity file tools render as edits, not sub-agents", () => {
  // agy 1.5.20's live edit_file as the transcript carries it: agy's own title
  // and `{}` output, the PascalCase arguments rewritten into the Edit card's
  // keys (`canonical_file_tool_input`), and the `edit` family the backend
  // gave it. In a checkout whose path has an `agent` segment it used to
  // render as a "Sub-agent starting…" card with `{}` under it.
  const PATH = "/Users/x/work/weiquan-agent/app/providers/deepseek.py"
  const TITLE = "File weiquan-agent/app/providers/deepseek.py"
  const INPUT = JSON.stringify({
    file_path: PATH,
    new_string: "timeout = 30",
    old_string: "timeout = 10",
  })

  it("draws a live edit_file as an edit of its file", () => {
    const { container } = renderParts([
      {
        type: "tool-call",
        toolCallId: "18f2eaf5-fbbe-4dd2-ae32-464f555f6fe4",
        toolName: toolRenderName({
          name: "edit_file",
          canonical: "edit",
          input: INPUT,
        }),
        nativeName: "edit_file",
        canonical: "edit",
        displayTitle: TITLE,
        input: INPUT,
        state: "output-available",
        output: "{}",
      },
    ])

    expect(container.textContent).not.toContain(
      enMessages.Folder.chat.contentParts.agentFallbackTitle
    )
    expect(container.textContent).toContain("deepseek.py")
    expect(container.textContent).toContain("timeout = 30")
  })

  it("keeps a call it can only name by its path off the sub-agent card", () => {
    const { container } = renderParts([
      {
        type: "tool-call",
        toolCallId: "18f2eaf5-fbbe-4dd2-ae32-464f555f6fe4",
        toolName: toolRenderName({
          name: "edit_file",
          canonical: "edit",
          input: "{}",
        }),
        nativeName: "edit_file",
        canonical: "edit",
        displayTitle: TITLE,
        input: "{}",
        state: "output-available",
        output: "{}",
      },
    ])

    expect(container.textContent).not.toContain(
      enMessages.Folder.chat.contentParts.agentFallbackTitle
    )
  })
})

describe("Antigravity MCP calls reach their dedicated rows", () => {
  it("reads the delegated task out of the unwrapped envelope", () => {
    // `{arguments: {…}, prompt: …}` is what the live stream carries (1.1 sent it
    // as-is; 1.2's flattened copy is folded back in `acp/connection.rs`) and
    // what `parsers/antigravity.rs` now emits for history. The
    // card's argument walker peels `arguments`; the RAW envelope it replaces
    // (`{Arguments, ServerName, ToolName}`) is not a shape it can read, which
    // is why the unwrap has to happen in the parser.
    expect(
      parseDelegationInput(
        JSON.stringify({
          arguments: { agent_type: "codex", task: "run pnpm build" },
          prompt: "Delegating pnpm build to Codex CLI",
        })
      )
    ).toMatchObject({ agentType: "codex", task: "run pnpm build" })

    expect(
      parseDelegationInput(
        JSON.stringify({
          Arguments: { agent_type: "codex", task: "run pnpm build" },
          ServerName: "codeg-mcp",
          ToolName: "delegate_to_agent",
        })
      )
    ).toMatchObject({ agentType: null, task: null })
  })

  it("routes an unwrapped delegate_to_agent to the delegation row", () => {
    // `<server>_<tool>` + `{arguments: {…}}` is what the live stream sends and
    // what the history parser now emits; both must resolve to the same card.
    expect(normalizeToolName("codeg-mcp_delegate_to_agent")).toBe(
      "delegate_to_agent"
    )

    const { container } = renderParts([
      {
        type: "tool-call",
        toolCallId: "call_1199411",
        toolName: "codeg-mcp_delegate_to_agent",
        input: JSON.stringify({
          arguments: { agent_type: "codex", task: "run pnpm build" },
          prompt: "Delegating pnpm build to Codex CLI",
        }),
        state: "output-available",
        output:
          "Delegation successful. task_id=71718410-0e8c-4cb2-ab7e-7ebaddbca928.",
      },
    ])

    // The delegation row — the agent it went to and the task it was handed —
    // not the generic tool shell it once landed on.
    expect(
      screen.getByRole("img", { name: /^Delegated task/ })
    ).toBeInTheDocument()
    expect(container.textContent).toContain("run pnpm build")
    expect(container.textContent).not.toContain("call_mcp_tool")
    expect(container.textContent).not.toContain("ServerName")
  })

  it("routes an unwrapped get_delegation_status poll to the status row", () => {
    const { container } = renderParts([
      {
        type: "tool-call",
        toolCallId: "call_2951639",
        toolName: "codeg-mcp_get_delegation_status",
        input: JSON.stringify({
          arguments: {
            task_ids: ["71718410-0e8c-4cb2-ab7e-7ebaddbca928"],
            wait_ms: 15000,
          },
          prompt: "Waiting for Codex CLI delegation to complete",
        }),
        state: "output-available",
        output: JSON.stringify({
          tasks: [
            {
              agent_type: "codex",
              status: "completed",
              task_id: "71718410-0e8c-4cb2-ab7e-7ebaddbca928",
              message: "Build finished.",
            },
          ],
        }),
      },
    ])

    // The status row, reading the task id out of the peeled `arguments` — not
    // the generic tool shell, and not an empty render (which asserting only on
    // ABSENT strings would have accepted).
    expect(container.textContent).toContain("71718410")
    expect(container.textContent).toContain("Build finished.")
    expect(container.textContent).not.toContain("wait_ms")
  })
})
