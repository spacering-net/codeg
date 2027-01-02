import { describe, expect, it } from "vitest"

import {
  TOOL_CANONICALS,
  type ToolCall,
  type ToolCanonical,
} from "@/lib/agent-contract"
import {
  aliasToolInputKeys,
  codegToolName,
  familyOfRenderName,
  isCodexMcpInput,
  normalizeToolName,
  toolCallFamily,
  toolInputText,
  toolRenderName,
} from "./tool-call-normalization"

function render(
  name: string,
  canonical: ToolCanonical,
  input?: unknown,
  inputStreaming?: string
): string {
  const call: Pick<
    ToolCall,
    "name" | "canonical" | "input" | "input_streaming"
  > = { name, canonical, input, input_streaming: inputStreaming }
  return toolRenderName(call)
}

describe("the tools agents have for one another", () => {
  const args = { title: "Page", task: "Build the page" }

  it("knows them behind Codeg's server, however a host spells it", () => {
    for (const name of [
      "mcp__codeg-mcp__start_agent",
      "codeg-mcp/start_agent",
      "codeg-mcp: start_agent",
      "codeg-mcp_start_agent",
      "codeg-mcp__start_agent",
      "mcp__codeg_mcp__start_agent",
      "mcp.codeg-mcp.start_agent",
      // Antigravity's.
      "mcp_codeg-mcp_start_agent",
      "Run mcp_codeg-mcp_start_agent",
      // Pi's.
      "codeg.start_agent",
    ]) {
      expect(codegToolName(name)).toBe("start_agent")
      expect(render(name, "codeg", args)).toBe("start_agent")
      expect(familyOfRenderName(name)).toBe("codeg")
    }
  })

  it("never takes another agent's tool of the name for one", () => {
    for (const name of ["list_agents", "stop_agent", "functions.stop_agent"]) {
      expect(codegToolName(name)).toBeNull()
      expect(familyOfRenderName(name)).not.toBe("codeg")
      expect(render(name, "other", { id: "a1" })).toBe(name)
    }
    for (const name of [
      "mcp__acme__stop_agent",
      "mcp__other-codeg__stop_agent",
      "mcp__other-mcp-codeg-mcp__stop_agent",
      "codeg-other/stop_agent",
      "other_codeg-mcp__stop_agent",
      "mcp__mycodeg__stop_agent",
      "mcpcodeg__stop_agent",
    ]) {
      expect(codegToolName(name)).toBeNull()
      // Nor when the call was taken for one of Codeg's.
      expect(render(name, "codeg", { session_id: 7 })).toBe(name)
    }
  })

  it("takes a bare name the backend vouches for", () => {
    expect(render("stop_agent", "codeg", { session_id: 7 })).toBe("stop_agent")
    expect(render("list_agents", "codeg", {})).toBe("list_agents")
    expect(
      render("use_mcp_tool", "codeg", {
        server_name: "codeg-mcp",
        tool_name: "list_agents",
      })
    ).toBe("list_agents")
  })
})

describe("aliasToolInputKeys", () => {
  it("fills the canonical names OpenCode spells in camelCase", () => {
    // The live wire shape of an OpenCode `write` / `edit` call: its ACP adapter
    // forwards the tool's own camelCase arguments, so the Write card found no
    // `file_path` and rendered "unknown" under a header naming the file.
    expect(
      aliasToolInputKeys({
        filePath: "src/app/minimal/page.tsx",
        content: "export const A = 1\n",
      })
    ).toEqual({
      filePath: "src/app/minimal/page.tsx",
      file_path: "src/app/minimal/page.tsx",
      content: "export const A = 1\n",
    })

    expect(
      aliasToolInputKeys({
        filePath: "src/app.ts",
        oldString: "a",
        newString: "b",
        replaceAll: true,
      })
    ).toMatchObject({
      file_path: "src/app.ts",
      old_string: "a",
      new_string: "b",
      replace_all: true,
    })
  })

  it("never overrides what the agent actually sent", () => {
    const input = { filePath: "camel.ts", file_path: "snake.ts" }
    expect(aliasToolInputKeys(input)).toBe(input)
  })

  it("is a no-op (same reference) on already-canonical and unrelated input", () => {
    // History is normalized in Rust, and snake_case agents never trip this —
    // returning the same object keeps `useMemo` consumers from re-rendering.
    const canonical = { file_path: "a.ts", old_string: "x", new_string: "y" }
    expect(aliasToolInputKeys(canonical)).toBe(canonical)

    const unrelated = { command: "pnpm test" }
    expect(aliasToolInputKeys(unrelated)).toBe(unrelated)

    expect(aliasToolInputKeys(null)).toBeNull()
  })

  it("ignores an alias whose value is null", () => {
    const input = { filePath: null, content: "x" }
    expect(aliasToolInputKeys(input)).toBe(input)
  })
})

describe("toolRenderName", () => {
  it("draws every family's plain call as a row that reads back as the family", () => {
    const plain: Record<ToolCanonical, string> = {
      shell: "Bash",
      background: "TaskOutput",
      read: "Read",
      write: "Write",
      edit: "Edit",
      search: "Grep",
      glob: "Glob",
      web_fetch: "WebFetch",
      web_search: "WebSearch",
      todo: "TodoWrite",
      subagent: "Task",
      plan_mode: "ExitPlanMode",
      question: "AskUserQuestion",
      skill: "Skill",
      monitor: "Monitor",
      image_view: "view_image",
      goal: "create_goal",
      lsp: "LSP",
      codeg: "mcp__codeg-mcp__delegate_to_agent",
      mcp: "mcp__linear__get_issue",
      other: "Teleport",
    }
    for (const canonical of TOOL_CANONICALS) {
      const name = render(plain[canonical], canonical, {})
      const family = familyOfRenderName(name)
      // `image_view` draws the read row; `other` keeps its own name.
      if (canonical === "image_view") expect(family).toBe("read")
      else expect(family).toBe(canonical)
    }
  })

  it("tells a shell's command apart from codex's exec_command", () => {
    expect(render("Bash", "shell")).toBe("bash")
    expect(render("functions.exec_command", "shell")).toBe("exec_command")
  })

  it("draws a code-mode script under the bash name, whatever its family", () => {
    const script = { code: "await tools.x()" }
    expect(render("execute", "other", script)).toBe("bash")
    expect(render("execute", "codeg", script)).toBe("bash")
    expect(render("execute", "shell", script)).toBe("bash")
  })

  it("narrows a background call to its row", () => {
    expect(render("write_stdin", "background")).toBe("write_stdin")
    expect(render("wait", "background")).toBe("wait")
    expect(render("KillBash", "background")).toBe("killshell")
    expect(render("TaskStop", "background")).toBe("taskstop")
  })

  it("narrows an edit to a patch by its name or its input", () => {
    expect(render("apply_patch", "edit")).toBe("apply_patch")
    expect(render("edit", "edit", "*** Begin Patch\n*** End Patch")).toBe(
      "apply_patch"
    )
    expect(render("NotebookEdit", "edit")).toBe("notebookedit")
    expect(render("str_replace", "edit")).toBe("edit")
  })

  it("narrows a glob to a listing", () => {
    expect(render("LS", "glob")).toBe("ls")
    expect(render("list_directory", "glob")).toBe("ls")
    expect(render("find", "glob")).toBe("glob")
  })

  it("keeps the to-do tool's own row", () => {
    expect(render("TaskCreate", "todo")).toBe("taskcreate")
    expect(render("update_plan", "todo")).toBe("todowrite")
  })

  it("names the plan-mode row", () => {
    expect(render("EnterPlanMode", "plan_mode")).toBe("enterplanmode")
    expect(render("plan_review", "plan_mode")).toBe("plan_review")
    expect(render("switch_mode", "plan_mode")).toBe("switch_mode")
  })

  it("names Codeg's own tools under any host prefix", () => {
    expect(render("mcp__codeg-mcp__get_delegation_status", "codeg")).toBe(
      "get_delegation_status"
    )
    expect(render("codeg-delegate/cancel_delegation", "codeg")).toBe(
      "cancel_delegation"
    )
    expect(render("codeg.check_user_feedback", "codeg")).toBe(
      "check_user_feedback"
    )
  })

  it("names a goal call, defaulting to an update", () => {
    expect(render("mcp__codeg__create_goal", "goal")).toBe("create_goal")
    expect(render("goal", "goal")).toBe("update_goal")
  })

  it("names an MCP call by its server and tool", () => {
    expect(render("mcp__linear__get_issue", "mcp")).toBe(
      "mcp__linear__get_issue"
    )
    expect(
      render("use_mcp_tool", "mcp", {
        server_name: "linear",
        tool_name: "get_issue",
        arguments: {},
      })
    ).toBe("mcp__linear__get_issue")
    expect(render("mcp_call", "mcp", { server: "probe", tool: "echo" })).toBe(
      "mcp__probe__echo"
    )
    expect(render("probe/echo", "mcp")).toBe("mcp__probe__echo")
  })

  it("keeps an unmodelled tool's own name", () => {
    expect(render("Teleport", "other")).toBe("Teleport")
    expect(render("codex_script", "other")).toBe("codex_script")
    expect(render("", "other")).toBe("tool")
  })
})

describe("familyOfRenderName", () => {
  it("reads a render name back as its family", () => {
    expect(familyOfRenderName("bash")).toBe("shell")
    expect(familyOfRenderName("TaskOutput")).toBe("background")
    expect(familyOfRenderName("grep")).toBe("search")
    expect(familyOfRenderName("collab_agent")).toBe("subagent")
    expect(familyOfRenderName("mcp__x__y")).toBe("mcp")
    expect(familyOfRenderName("mcp__codeg-mcp__get_delegation_status")).toBe(
      "codeg"
    )
    expect(familyOfRenderName("mcp__codeg__create_goal")).toBe("goal")
    expect(familyOfRenderName("ask_user_question")).toBe("question")
    expect(familyOfRenderName("Teleport")).toBe("other")
  })
})

describe("toolCallFamily", () => {
  it("takes the item's family over what the name says", () => {
    expect(toolCallFamily({ canonical: "mcp", toolName: "bash" })).toBe("mcp")
    expect(toolCallFamily({ toolName: "bash" })).toBe("shell")
  })
})

describe("normalizeToolName", () => {
  it("collapses Codeg's tools under any prefix, lower-cases render names", () => {
    expect(normalizeToolName("mcp__codeg-mcp__delegate_to_agent")).toBe(
      "delegate_to_agent"
    )
    expect(normalizeToolName("codeg-mcp/ask_user_question")).toBe("question")
    expect(normalizeToolName("Bash")).toBe("bash")
    expect(normalizeToolName("TaskOutput")).toBe("taskoutput")
  })

  it("keeps any other name as spelled, and an empty one as tool", () => {
    expect(normalizeToolName("Teleport")).toBe("Teleport")
    expect(normalizeToolName("  ")).toBe("tool")
  })

  it("is idempotent on what toolRenderName produces", () => {
    for (const name of ["bash", "read", "get_delegation_status", "question"]) {
      expect(normalizeToolName(normalizeToolName(name))).toBe(
        normalizeToolName(name)
      )
    }
  })
})

describe("codegToolName", () => {
  it("names Codeg's own tools and nothing else", () => {
    expect(codegToolName("mcp__codeg-mcp__resume_delegation")).toBe(
      "resume_delegation"
    )
    expect(codegToolName("my_delegate_to_agent_tool")).toBeNull()
    expect(codegToolName("Bash")).toBeNull()
  })
})

describe("toolInputText", () => {
  it("serializes a structured input, keeps a string, falls back to the stream", () => {
    expect(toolInputText({ input: { a: 1 } })).toBe('{"a":1}')
    expect(toolInputText({ input: "raw" })).toBe("raw")
    expect(toolInputText({ input_streaming: '{"a' })).toBe('{"a')
    expect(toolInputText({})).toBeNull()
  })
})

describe("isCodexMcpInput", () => {
  it("recognizes only the bare {server, tool, arguments} envelope", () => {
    expect(isCodexMcpInput({ server: "s", tool: "t", arguments: {} })).toBe(
      true
    )
    expect(isCodexMcpInput({ server: "s", tool: "t", extra: 1 })).toBe(false)
    expect(isCodexMcpInput({ server: "", tool: "t" })).toBe(false)
  })
})
