import { fireEvent, screen, waitFor } from "@testing-library/react"
import { toast } from "sonner"
import { beforeEach, describe, expect, it, vi } from "vitest"

import { AgentAdvancedSection } from "./advanced"
import { movedCopies } from "./advanced/json"
import { splitPath } from "./file-path"
import { AgentInstructionsSection } from "./instructions-section"
import {
  agentInfo,
  agentPage,
  configWritten,
  showSection,
} from "./test-fixtures"
import { discardTexts } from "./text-drafts"
import { AgentToolsSection } from "./tools-section"

vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

const save = () => screen.getByRole("button", { name: "Save" })

beforeEach(() => {
  vi.clearAllMocks()
  discardTexts()
  vi.spyOn(console, "error").mockImplementation(() => {})
})

describe("the instructions", () => {
  const gemini = agentInfo({
    agent_type: "gemini",
    system_instructions_file_path: "C:/Users/test/.gemini/GEMINI.md",
    system_instructions_content: "# You are a helpful assistant",
  })
  const field = () => screen.getByLabelText("System Instructions")

  it("are written to the file they were read from", async () => {
    const page = agentPage(gemini)
    showSection(page, <AgentInstructionsSection />)
    expect(field()).toHaveValue("# You are a helpful assistant")
    // The file's name stays in view; the full path is the tooltip.
    expect(screen.getByText("GEMINI.md")).toBeInTheDocument()
    expect(
      screen.getByTitle("C:/Users/test/.gemini/GEMINI.md")
    ).toBeInTheDocument()
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull()

    fireEvent.change(field(), { target: { value: "# Always write tests" } })
    fireEvent.click(save())
    await waitFor(() => expect(toast.success).toHaveBeenCalled())
    expect(configWritten(page)).toEqual({
      params: {
        system_instructions_content: "# Always write tests",
        system_instructions_file_path: "C:/Users/test/.gemini/GEMINI.md",
      },
      known: { system_instructions_content: "# Always write tests" },
    })
  })

  // The agent's folder was changed meanwhile: that is another file.
  it("don't take what is typed along to another file", () => {
    const { show } = showSection(
      agentPage(gemini),
      <AgentInstructionsSection />
    )
    fireEvent.change(field(), { target: { value: "# Draft" } })
    show({
      ...gemini,
      system_instructions_file_path: "D:/work/.gemini/GEMINI.md",
      system_instructions_content: "# At work",
    })
    expect(field()).toHaveValue("# At work")
    show(gemini)
    expect(field()).toHaveValue("# Draft")
  })

  it("stay as typed when they can't be stored, until they are discarded", async () => {
    const page = agentPage(gemini, {
      writeConfig: vi.fn(async () => {
        throw new Error("read-only file")
      }),
    })
    showSection(page, <AgentInstructionsSection />)
    fireEvent.change(field(), { target: { value: "# Draft" } })
    fireEvent.click(save())
    expect(await screen.findByText("read-only file")).toBeInTheDocument()
    expect(field()).toHaveValue("# Draft")
    expect(toast.success).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole("button", { name: "Discard changes" }))
    expect(field()).toHaveValue("# You are a helpful assistant")
    expect(screen.queryByText("read-only file")).toBeNull()
  })

  it("say so when the file changed under what is typed", () => {
    const { show } = showSection(
      agentPage(gemini),
      <AgentInstructionsSection />
    )
    fireEvent.change(field(), { target: { value: "# Draft" } })
    show({ ...gemini, system_instructions_content: "# From the terminal" })
    expect(field()).toHaveValue("# Draft")
    fireEvent.click(
      screen.getByRole("button", { name: "Load the new content" })
    )
    expect(field()).toHaveValue("# From the terminal")
  })

  it("aren't there for an agent without such a file", () => {
    const { container } = showSection(
      agentPage(agentInfo({ system_instructions_file_path: null })),
      <AgentInstructionsSection />
    )
    expect(container).toBeEmptyDOMElement()
  })
})

describe("splitPath", () => {
  it.each([
    ["/home/me/.claude/CLAUDE.md", "/home/me/.claude/", "CLAUDE.md"],
    ["C:\\Users\\me\\AGENTS.md", "C:\\Users\\me\\", "AGENTS.md"],
    ["AGENTS.md", "", "AGENTS.md"],
  ])("cuts %s before its name", (path, dir, name) => {
    expect(splitPath(path)).toEqual({ dir, name })
  })
})

describe("Advanced", () => {
  const variables = () =>
    screen.getByRole("textbox", { name: "Environment Variables" })

  it("has only the variables of an agent without a file of its own", () => {
    const page = agentPage(
      agentInfo({
        agent_type: "zcode",
        env: { ZCODE_BIN: "C:/My ZCode/zcode.cjs", ZCODE_NODE: "node.exe" },
      })
    )
    showSection(page, <AgentAdvancedSection />)
    expect(screen.getAllByRole("textbox")).toEqual([variables()])
    expect(variables()).toHaveValue(
      "ZCODE_BIN=C:/My ZCode/zcode.cjs\nZCODE_NODE=node.exe"
    )
    expect(screen.getByText(/set ZCODE_BIN \(CLI\)/)).toBeInTheDocument()

    // Written whole: a line taken out is a variable less.
    fireEvent.change(variables(), { target: { value: "ZCODE_NODE=node" } })
    fireEvent.click(save())
    expect(page.replaceEnv).toHaveBeenCalledWith("zcode", {
      ZCODE_NODE: "node",
    })
  })

  // Codeg knows no file of its: an editor would save into nothing.
  it("has only the variables of OpenClaw too", () => {
    showSection(
      agentPage(agentInfo({ agent_type: "open_claw", config_json: "{}" })),
      <AgentAdvancedSection />
    )
    expect(screen.getAllByRole("textbox")).toEqual([variables()])
  })

  it("names the lines that are no variable", () => {
    showSection(agentPage(agentInfo()), <AgentAdvancedSection />)
    fireEvent.change(variables(), { target: { value: "A=1\nno sign" } })
    expect(
      screen.getByText("These lines aren’t NAME=value: 2")
    ).toBeInTheDocument()
    expect(save()).toBeDisabled()
  })

  it("writes what moved in a settings file, also where Codeg has a copy", async () => {
    const page = agentPage(
      agentInfo({
        agent_type: "claude_code",
        env: { ANTHROPIC_MODEL: "a", OTHER: "1" },
        config_json: JSON.stringify({
          theme: "dark",
          env: { ANTHROPIC_MODEL: "a", KEPT: "x" },
        }),
      })
    )
    showSection(page, <AgentAdvancedSection />)
    fireEvent.change(
      screen.getByRole("textbox", { name: "Native JSON Config" }),
      { target: { value: '{ "theme": "light", "env": { "KEPT": "x" } }' } }
    )
    fireEvent.click(save())
    await waitFor(() => expect(page.writeConfig).toHaveBeenCalled())
    const change = configWritten(page)
    expect(JSON.parse(change?.params?.config_json ?? "")).toEqual({
      theme: "light",
      env: { ANTHROPIC_MODEL: null },
    })
    expect(change?.env).toEqual({ ANTHROPIC_MODEL: null })
  })

  it("doesn't touch copies of variables the edit left alone", () => {
    const env = { A: "agent's own", B: "2" }
    expect(
      movedCopies(env, { env: { A: "1", B: "1" } }, { env: { A: "1" } })
    ).toEqual({ B: null })
    expect(movedCopies(env, { env: { C: "1" } }, {})).toBeNull()
  })

  it("keeps OpenCode's comments, and refuses what it couldn't read", () => {
    const page = agentPage(
      agentInfo({ agent_type: "open_code", config_json: "{}" })
    )
    showSection(page, <AgentAdvancedSection />)
    const file = screen.getByRole("textbox", {
      name: "OpenCode Native JSON Config",
    })
    fireEvent.change(file, { target: { value: "{ broken" } })
    expect(save()).toBeDisabled()
    const text = '{\n  // mine\n  "model": "a/b"\n}\n'
    fireEvent.change(file, { target: { value: text } })
    fireEvent.click(save())
    expect(configWritten(page)?.params).toEqual({ config_json: text })
  })

  it("tells Codex's config.toml apart from what another one wrote", () => {
    const page = agentPage(
      agentInfo({ agent_type: "codex", codex_config_toml: 'model = "a"\n' })
    )
    showSection(page, <AgentAdvancedSection />)
    fireEvent.change(
      screen.getByRole("textbox", { name: "config.toml (native)" }),
      { target: { value: 'model = "b"\n' } }
    )
    fireEvent.click(save())
    expect(configWritten(page)?.params).toEqual({
      codex_config_toml: 'model = "b"\n',
      codex_config_toml_baseline: 'model = "a"\n',
    })
  })
})

describe("who handles files and commands", () => {
  it("is written either way", () => {
    const page = agentPage(agentInfo())
    showSection(page, <AgentToolsSection />)
    fireEvent.click(
      screen.getByRole("switch", {
        name: "Let the agent handle files and commands",
      })
    )
    expect(page.writeEnv).toHaveBeenCalledWith("gemini", {
      CODEG_ACP_HOST_TOOLS: "agent",
    })
  })
})
